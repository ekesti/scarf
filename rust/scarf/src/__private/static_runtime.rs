//! In-process zero-glibc Linux Static-PIE runtime for `scarf`.
//!
//! When Go builds with `-tags scarf_static` on `linux/{amd64,arm64}`, Go maps a
//! self-contained musl Static-PIE binary directly into its own address space
//! and boots its `_start` on a dedicated `clone(CLONE_VM | CLONE_THREAD)`
//! thread with all blockable signals masked. Go goroutines and Rust worker
//! threads share the exact same virtual address space (zero-copy slices and
//! `OwnedBytes`) while keeping completely isolated TLS (`%fs` / `TPIDR_EL0`)
//! and communicating through unidirectional 2-cache-line atomic call slots with
//! adaptive spin + private `futex` fallback.

use std::cell::{Cell, UnsafeCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::abi::STATUS_PANIC;
use super::callback::{CB_METHOD_WAKE, CB_STATUS_ERR, CB_STATUS_OK};

pub const STATIC_MAGIC: u64 = 0x5343_4152_4653_5441; // "SCARFSTA"
pub const STATIC_VERSION: u32 = 3;

pub const MAX_WORKERS: usize = 64;
pub const MAX_ARGS: usize = 32;
pub const INLINE_ARGS: usize = 5;
pub const OVERFLOW_ARGS: usize = MAX_ARGS - INLINE_ARGS;
pub const MAX_ASYNC_CB: usize = 32;
pub const WAKE_RING_CAP: usize = 1024;
pub const WAKE_RING_MASK: usize = WAKE_RING_CAP - 1;

pub const REQ_CALL: u32 = 1;
pub const REQ_CB_DONE: u32 = 2;
pub const REQ_SHUTDOWN: u32 = 3;
pub const REQ_NESTED_CALL: u32 = 4;

pub const RESP_DONE: u32 = 1;
pub const RESP_CB_REQ: u32 = 2;
pub const RESP_NESTED_DONE: u32 = 3;

pub const ASYNC_CB_FREE: u32 = 0;
pub const ASYNC_CB_CLAIMED: u32 = 1;
pub const ASYNC_CB_REQ: u32 = 2;
pub const ASYNC_CB_DONE: u32 = 3;
pub const ASYNC_CB_RUNNING: u32 = 4;

pub const WAKE_KIND_WAKE: u32 = 1;

/// Unidirectional 2-cache-line CallSlot (512 bytes, 128-byte aligned).
///
/// - Bytes 0..63 (Go -> Rust line): `req_seq`, `req_kind`, `rust_sleeping`,
///   `argc`, `fn_ptr`, and the first 5 arguments (`args_lo`). On the hot path
///   only Go writes this line and only Rust reads it.
/// - Bytes 64..127 (Rust -> Go line): `resp_seq`, `resp_kind`, `go_sleeping`,
///   `ret`, and `cb_ret` (written by Go on callback reply). On the hot path
///   only Rust writes this line and only Go reads it.
/// - Bytes 128..511: overflow arguments (`args_hi`) and synchronous callback
///   arguments (`cb_args`).
#[repr(C, align(128))]
pub struct CallSlot {
    // --- Cache line 0 (bytes 0..63): Go -> Rust ---
    pub req_seq: AtomicU32,
    pub req_kind: UnsafeCell<u32>,
    pub rust_sleeping: AtomicU32,
    pub argc: UnsafeCell<u32>,
    pub fn_ptr: UnsafeCell<usize>,
    pub args_lo: UnsafeCell<[usize; INLINE_ARGS]>,

    // --- Cache line 1 (bytes 64..127): Rust -> Go ---
    pub resp_seq: AtomicU32,
    pub resp_kind: UnsafeCell<u32>,
    pub go_sleeping: AtomicU32,
    pub _rpad0: u32,
    pub ret: UnsafeCell<usize>,
    pub _rpad1: [u8; 40],

    // --- Cache lines 2..7 (bytes 128..511): overflow args & callback ---
    pub args_hi: UnsafeCell<[usize; OVERFLOW_ARGS]>,
    pub cb_args: UnsafeCell<[usize; 7]>,
    pub cb_ret: UnsafeCell<usize>,
    pub _tail_pad: [u8; 104],
}

// SAFETY: Access to `UnsafeCell` fields is strictly synchronized by the
// monotonic `req_seq` / `resp_seq` release-acquire handoff between one Go
// goroutine and one dedicated Rust worker thread.
unsafe impl Sync for CallSlot {}

#[repr(C, align(128))]
pub struct AsyncCbSlot {
    pub state: AtomicU32,
    pub rust_sleeping: AtomicU32,
    pub cb_args: UnsafeCell<[usize; 7]>,
    pub cb_ret: UnsafeCell<usize>,
    pub _pad: [u8; 56],
}

// SAFETY: Access to `cb_args`/`cb_ret` is synchronized by `state` transitions.
unsafe impl Sync for AsyncCbSlot {}

#[repr(C)]
pub struct WakeEvent {
    pub seq: AtomicU64,
    pub cb_id: UnsafeCell<u64>,
    pub kind: UnsafeCell<u32>,
    pub _pad: u32,
}

// SAFETY: Access to `cb_id`/`kind` is synchronized by Vyukov `seq` ownership.
unsafe impl Sync for WakeEvent {}

#[repr(C, align(128))]
pub struct ControlBlock {
    pub magic: u64,
    pub version: u32,
    pub ready: AtomicU32,
    pub shutdown: AtomicU32,
    pub spin_iters: u32,
    pub trampoline_addr: AtomicUsize,
    pub worker_count: AtomicU32,
    pub want_workers: AtomicU32,
    pub async_cb_notify: AtomicU32,
    pub async_cb_go_sleeping: AtomicU32,
    pub wake_head: AtomicU64,
    pub wake_tail: AtomicU64,
    pub struct_size: u64,
    pub slots_offset: u64,
    pub async_cb_offset: u64,
    pub wake_ring_offset: u64,
    pub child_tid: AtomicU32,
    pub spawn_capped: AtomicU32,
    pub _hdr_pad: [u8; 24],
    pub slots: [CallSlot; MAX_WORKERS],
    pub async_cb_slots: [AsyncCbSlot; MAX_ASYNC_CB],
    pub wake_ring: [WakeEvent; WAKE_RING_CAP],
}

const _: () = {
    assert!(std::mem::size_of::<CallSlot>() == 512);
    assert!(std::mem::align_of::<CallSlot>() == 128);
    assert!(std::mem::offset_of!(CallSlot, resp_seq) == 64);
    assert!(std::mem::offset_of!(CallSlot, args_hi) == 128);
    assert!(std::mem::size_of::<AsyncCbSlot>() == 128);
    assert!(std::mem::align_of::<AsyncCbSlot>() == 128);
    assert!(std::mem::size_of::<WakeEvent>() == 24);
    assert!(std::mem::offset_of!(ControlBlock, slots) == 128);
    assert!(std::mem::offset_of!(ControlBlock, async_cb_slots) == 128 + MAX_WORKERS * 512);
    assert!(
        std::mem::offset_of!(ControlBlock, wake_ring)
            == 128 + MAX_WORKERS * 512 + MAX_ASYNC_CB * 128
    );
};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod imp {
    use super::{
        ASYNC_CB_CLAIMED, ASYNC_CB_DONE, ASYNC_CB_FREE, ASYNC_CB_REQ, AssertUnwindSafe,
        AsyncCbSlot, AtomicU32, AtomicUsize, CB_METHOD_WAKE, CB_STATUS_ERR, CB_STATUS_OK, CallSlot,
        Cell, ControlBlock, INLINE_ARGS, MAX_WORKERS, OVERFLOW_ARGS, Ordering, REQ_CB_DONE,
        REQ_NESTED_CALL, REQ_SHUTDOWN, RESP_CB_REQ, RESP_DONE, RESP_NESTED_DONE, STATIC_MAGIC,
        STATIC_VERSION, STATUS_PANIC, WAKE_KIND_WAKE, WAKE_RING_MASK, catch_unwind,
    };

    const FUTEX_WAIT_PRIVATE: usize = 128;
    const FUTEX_WAKE_PRIVATE: usize = 129;

    static CTRL_PTR: AtomicUsize = AtomicUsize::new(0);

    struct WorkerState {
        slot: *const CallSlot,
        last_req: u32,
        last_resp: u32,
        spin_iters: u32,
    }

    thread_local! {
        static WORKER_STATE_PTR: Cell<*mut WorkerState> = const { Cell::new(std::ptr::null_mut()) };
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn futex_wait(addr: &AtomicU32, expected: u32) {
        let ptr = (addr as *const AtomicU32) as usize;
        unsafe {
            let mut ret: isize;
            core::arch::asm!(
                "syscall",
                inlateout("rax") 202usize => ret,
                in("rdi") ptr,
                in("rsi") FUTEX_WAIT_PRIVATE,
                in("rdx") expected as usize,
                in("r10") 0usize,
                in("r8") 0usize,
                in("r9") 0usize,
                lateout("rcx") _,
                lateout("r11") _,
                options(nostack),
            );
            let _ = ret;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn futex_wake(addr: &AtomicU32, count: u32) {
        let ptr = (addr as *const AtomicU32) as usize;
        unsafe {
            let mut ret: isize;
            core::arch::asm!(
                "syscall",
                inlateout("rax") 202usize => ret,
                in("rdi") ptr,
                in("rsi") FUTEX_WAKE_PRIVATE,
                in("rdx") count as usize,
                in("r10") 0usize,
                in("r8") 0usize,
                in("r9") 0usize,
                lateout("rcx") _,
                lateout("r11") _,
                options(nostack),
            );
            let _ = ret;
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn exit_current_thread(code: usize) -> ! {
        unsafe {
            core::arch::asm!(
                "syscall",
                in("rax") 60usize,
                in("rdi") code,
                options(noreturn, nostack),
            );
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn futex_wait(addr: &AtomicU32, expected: u32) {
        let ptr = (addr as *const AtomicU32) as usize;
        unsafe {
            let mut ret: isize;
            core::arch::asm!(
                "svc #0",
                in("x8") 98usize,
                inlateout("x0") ptr => ret,
                in("x1") FUTEX_WAIT_PRIVATE,
                in("x2") expected as usize,
                in("x3") 0usize,
                in("x4") 0usize,
                in("x5") 0usize,
                options(nostack),
            );
            let _ = ret;
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn futex_wake(addr: &AtomicU32, count: u32) {
        let ptr = (addr as *const AtomicU32) as usize;
        unsafe {
            let mut ret: isize;
            core::arch::asm!(
                "svc #0",
                in("x8") 98usize,
                inlateout("x0") ptr => ret,
                in("x1") FUTEX_WAKE_PRIVATE,
                in("x2") count as usize,
                in("x3") 0usize,
                in("x4") 0usize,
                in("x5") 0usize,
                options(nostack),
            );
            let _ = ret;
        }
    }

    #[cfg(target_arch = "aarch64")]
    fn exit_current_thread(code: usize) -> ! {
        unsafe {
            core::arch::asm!(
                "svc #0",
                in("x8") 93usize,
                in("x0") code,
                options(noreturn, nostack),
            );
        }
    }

    #[inline]
    fn wait_next_req(slot: &CallSlot, last_req: u32, spin_iters: u32) -> u32 {
        for _ in 0..spin_iters {
            let seq = slot.req_seq.load(Ordering::Acquire);
            if seq != last_req {
                return seq;
            }
            core::hint::spin_loop();
        }
        loop {
            slot.rust_sleeping.store(1, Ordering::SeqCst);
            let seq = slot.req_seq.load(Ordering::SeqCst);
            if seq != last_req {
                slot.rust_sleeping.store(0, Ordering::Relaxed);
                return seq;
            }
            futex_wait(&slot.req_seq, last_req);
            slot.rust_sleeping.store(0, Ordering::Relaxed);
        }
    }

    #[inline]
    fn send_resp(slot: &CallSlot, next_resp: u32, kind: u32) {
        unsafe {
            *slot.resp_kind.get() = kind;
        }
        slot.resp_seq.store(next_resp, Ordering::SeqCst);
        if slot.go_sleeping.load(Ordering::SeqCst) != 0 {
            futex_wake(&slot.resp_seq, 1);
        }
    }

    #[inline]
    fn notify_async_go(ctrl: &ControlBlock) {
        ctrl.async_cb_notify.fetch_add(1, Ordering::SeqCst);
        if ctrl.async_cb_go_sleeping.load(Ordering::SeqCst) != 0 {
            futex_wake(&ctrl.async_cb_notify, 1);
        }
    }

    fn push_wake_event(ctrl: &ControlBlock, cb_id: u64) {
        loop {
            let pos = ctrl.wake_head.load(Ordering::Relaxed);
            let cell = &ctrl.wake_ring[(pos as usize) & WAKE_RING_MASK];
            let seq = cell.seq.load(Ordering::Acquire);
            let diff = seq.wrapping_sub(pos) as i64;
            if diff == 0 {
                if ctrl
                    .wake_head
                    .compare_exchange_weak(pos, pos + 1, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    unsafe {
                        *cell.cb_id.get() = cb_id;
                        *cell.kind.get() = WAKE_KIND_WAKE;
                    }
                    cell.seq.store(pos + 1, Ordering::Release);
                    notify_async_go(ctrl);
                    return;
                }
            } else if diff < 0 {
                if ctrl.shutdown.load(Ordering::Relaxed) != 0 {
                    return;
                }
                core::hint::spin_loop();
            }
        }
    }

    fn claim_async_cb_slot(ctrl: &ControlBlock) -> Option<&AsyncCbSlot> {
        loop {
            for s in &ctrl.async_cb_slots {
                if s.state.load(Ordering::Relaxed) == ASYNC_CB_FREE
                    && s.state
                        .compare_exchange(
                            ASYNC_CB_FREE,
                            ASYNC_CB_CLAIMED,
                            Ordering::Acquire,
                            Ordering::Relaxed,
                        )
                        .is_ok()
                {
                    return Some(s);
                }
            }
            if ctrl.shutdown.load(Ordering::Relaxed) != 0 {
                return None;
            }
            std::thread::yield_now();
        }
    }

    fn invoke_background_cb(ctrl: &ControlBlock, args: [usize; 7]) -> usize {
        let Some(slot) = claim_async_cb_slot(ctrl) else {
            return CB_STATUS_ERR;
        };
        unsafe {
            *slot.cb_args.get() = args;
            *slot.cb_ret.get() = 0;
        }
        slot.state.store(ASYNC_CB_REQ, Ordering::SeqCst);
        notify_async_go(ctrl);

        let spin_iters = ctrl.spin_iters;
        for _ in 0..spin_iters {
            if slot.state.load(Ordering::Acquire) == ASYNC_CB_DONE {
                let ret = unsafe { *slot.cb_ret.get() };
                slot.state.store(ASYNC_CB_FREE, Ordering::Release);
                return ret;
            }
            core::hint::spin_loop();
        }
        loop {
            slot.rust_sleeping.store(1, Ordering::SeqCst);
            let st = slot.state.load(Ordering::SeqCst);
            if st == ASYNC_CB_DONE {
                slot.rust_sleeping.store(0, Ordering::Relaxed);
                let ret = unsafe { *slot.cb_ret.get() };
                slot.state.store(ASYNC_CB_FREE, Ordering::Release);
                return ret;
            }
            futex_wait(&slot.state, st);
            slot.rust_sleeping.store(0, Ordering::Relaxed);
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn __scarf_static_trampoline(
        cb_id: usize,
        method_id: usize,
        req_ptr: usize,
        req_len: usize,
        out_ptr: usize,
        out_cap: usize,
        out_meta: usize,
    ) -> usize {
        let ctrl_addr = CTRL_PTR.load(Ordering::Acquire);
        if ctrl_addr == 0 {
            return CB_STATUS_ERR;
        }
        let ctrl = unsafe { &*(ctrl_addr as *const ControlBlock) };

        if method_id == CB_METHOD_WAKE {
            push_wake_event(ctrl, cb_id as u64);
            return CB_STATUS_OK;
        }

        let args = [
            cb_id, method_id, req_ptr, req_len, out_ptr, out_cap, out_meta,
        ];

        let state_ptr = WORKER_STATE_PTR.with(Cell::get);
        if !state_ptr.is_null() {
            // SAFETY: `state_ptr` lives on the current worker thread's stack
            // for the entire lifetime of `worker_loop`.
            let st = unsafe { &mut *state_ptr };
            let slot = unsafe { &*st.slot };
            unsafe {
                *slot.cb_args.get() = args;
                *slot.cb_ret.get() = 0;
            }
            st.last_resp = st.last_resp.wrapping_add(1);
            send_resp(slot, st.last_resp, RESP_CB_REQ);
            loop {
                let next_req = wait_next_req(slot, st.last_req, st.spin_iters);
                st.last_req = next_req;
                let kind = unsafe { *slot.req_kind.get() };
                if kind == REQ_CB_DONE {
                    return unsafe { *slot.cb_ret.get() };
                }
                if kind == REQ_NESTED_CALL {
                    // When all worker slots are saturated inside Go callbacks,
                    // Go may route a nested call back onto a paused worker slot
                    // to guarantee deadlock-free recursion.
                    let nested_ret = invoke_raw_guarded(slot);
                    let next_resp = st.last_resp.wrapping_add(1);
                    st.last_resp = next_resp;
                    unsafe {
                        *slot.ret.get() = nested_ret;
                    }
                    send_resp(slot, next_resp, RESP_NESTED_DONE);
                    continue;
                }
                return CB_STATUS_ERR;
            }
        }

        invoke_background_cb(ctrl, args)
    }

    #[inline(always)]
    unsafe fn invoke_raw(slot: &CallSlot) -> usize {
        unsafe {
            let fn_ptr = *slot.fn_ptr.get();
            let argc = *slot.argc.get();
            let lo = &*slot.args_lo.get();
            match argc {
                0 => std::mem::transmute::<usize, extern "C" fn() -> usize>(fn_ptr)(),
                1 => std::mem::transmute::<usize, extern "C" fn(usize) -> usize>(fn_ptr)(lo[0]),
                2 => std::mem::transmute::<usize, extern "C" fn(usize, usize) -> usize>(fn_ptr)(
                    lo[0], lo[1],
                ),
                3 => std::mem::transmute::<usize, extern "C" fn(usize, usize, usize) -> usize>(
                    fn_ptr,
                )(lo[0], lo[1], lo[2]),
                4 => {
                    std::mem::transmute::<usize, extern "C" fn(usize, usize, usize, usize) -> usize>(
                        fn_ptr,
                    )(lo[0], lo[1], lo[2], lo[3])
                }
                5 => std::mem::transmute::<
                    usize,
                    extern "C" fn(usize, usize, usize, usize, usize) -> usize,
                >(fn_ptr)(lo[0], lo[1], lo[2], lo[3], lo[4]),
                _ => invoke_raw_many(fn_ptr, argc, lo, &*slot.args_hi.get()),
            }
        }
    }

    #[cold]
    unsafe fn invoke_raw_many(
        fn_ptr: usize,
        argc: u32,
        lo: &[usize; INLINE_ARGS],
        hi: &[usize; OVERFLOW_ARGS],
    ) -> usize {
        unsafe {
            match argc {
                6 => std::mem::transmute::<
                    usize,
                    extern "C" fn(usize, usize, usize, usize, usize, usize) -> usize,
                >(fn_ptr)(lo[0], lo[1], lo[2], lo[3], lo[4], hi[0]),
                7 => std::mem::transmute::<
                    usize,
                    extern "C" fn(usize, usize, usize, usize, usize, usize, usize) -> usize,
                >(fn_ptr)(lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1]),
                8 => std::mem::transmute::<
                    usize,
                    extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> usize,
                >(fn_ptr)(
                    lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1], hi[2]
                ),
                9 => std::mem::transmute::<
                    usize,
                    extern "C" fn(
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                    ) -> usize,
                >(fn_ptr)(
                    lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1], hi[2], hi[3],
                ),
                10 => std::mem::transmute::<
                    usize,
                    extern "C" fn(
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                    ) -> usize,
                >(fn_ptr)(
                    lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1], hi[2], hi[3], hi[4],
                ),
                11 => std::mem::transmute::<
                    usize,
                    extern "C" fn(
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                    ) -> usize,
                >(fn_ptr)(
                    lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1], hi[2], hi[3], hi[4], hi[5],
                ),
                12 => std::mem::transmute::<
                    usize,
                    extern "C" fn(
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                    ) -> usize,
                >(fn_ptr)(
                    lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1], hi[2], hi[3], hi[4], hi[5],
                    hi[6],
                ),
                _ => std::mem::transmute::<
                    usize,
                    extern "C" fn(
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                        usize,
                    ) -> usize,
                >(fn_ptr)(
                    lo[0], lo[1], lo[2], lo[3], lo[4], hi[0], hi[1], hi[2], hi[3], hi[4], hi[5],
                    hi[6], hi[7], hi[8], hi[9], hi[10], hi[11], hi[12], hi[13], hi[14], hi[15],
                    hi[16], hi[17], hi[18], hi[19], hi[20], hi[21], hi[22], hi[23], hi[24], hi[25],
                    hi[26],
                ),
            }
        }
    }

    #[inline]
    fn invoke_raw_guarded(slot: &CallSlot) -> usize {
        catch_unwind(AssertUnwindSafe(|| unsafe { invoke_raw(slot) })).unwrap_or(STATUS_PANIC)
    }

    fn worker_loop(ctrl_addr: usize, slot_idx: usize) {
        let ctrl = unsafe { &*(ctrl_addr as *const ControlBlock) };
        let slot = &ctrl.slots[slot_idx];
        let spin_iters = ctrl.spin_iters;

        let mut state = WorkerState {
            slot: slot as *const CallSlot,
            last_req: 0,
            last_resp: 0,
            spin_iters,
        };
        let state_ptr = &raw mut state;

        // Bind TLS once for the worker thread's entire lifetime: zero TLS
        // accesses on the non-callback hot path.
        WORKER_STATE_PTR.with(|c| c.set(state_ptr));

        loop {
            let cur_last_req = unsafe { (*state_ptr).last_req };
            let next_req = wait_next_req(slot, cur_last_req, spin_iters);
            unsafe {
                (*state_ptr).last_req = next_req;
            }
            let kind = unsafe { *slot.req_kind.get() };
            if kind == REQ_SHUTDOWN || ctrl.shutdown.load(Ordering::Relaxed) != 0 {
                break;
            }

            let ret = invoke_raw_guarded(slot);

            let next_resp = unsafe {
                let r = (*state_ptr).last_resp.wrapping_add(1);
                (*state_ptr).last_resp = r;
                *slot.ret.get() = ret;
                r
            };
            send_resp(slot, next_resp, RESP_DONE);
        }

        WORKER_STATE_PTR.with(|c| c.set(std::ptr::null_mut()));
    }

    fn spawn_worker(ctrl_addr: usize, slot_idx: usize) -> bool {
        std::thread::Builder::new()
            .name(format!("scarf-w{slot_idx}"))
            .spawn(move || worker_loop(ctrl_addr, slot_idx))
            .is_ok()
    }

    pub fn run_static_main() -> ! {
        let Some(arg) = std::env::args().nth(1) else {
            eprintln!("scarf static-pie: missing control block address argument");
            exit_current_thread(1);
        };
        let Ok(ctrl_addr) = usize::from_str_radix(arg.trim_start_matches("0x"), 16) else {
            eprintln!("scarf static-pie: invalid control block address: {arg}");
            exit_current_thread(1);
        };
        if ctrl_addr == 0 {
            exit_current_thread(1);
        }

        let ctrl = unsafe { &*(ctrl_addr as *const ControlBlock) };
        if ctrl.magic != STATIC_MAGIC
            || ctrl.version != STATIC_VERSION
            || ctrl.struct_size as usize != std::mem::size_of::<ControlBlock>()
            || ctrl.slots_offset as usize != std::mem::offset_of!(ControlBlock, slots)
            || ctrl.async_cb_offset as usize != std::mem::offset_of!(ControlBlock, async_cb_slots)
            || ctrl.wake_ring_offset as usize != std::mem::offset_of!(ControlBlock, wake_ring)
        {
            ctrl.ready.store(2, Ordering::SeqCst);
            futex_wake(&ctrl.ready, i32::MAX as u32);
            exit_current_thread(2);
        }

        CTRL_PTR.store(ctrl_addr, Ordering::Release);
        ctrl.trampoline_addr.store(
            __scarf_static_trampoline as *const () as usize,
            Ordering::Release,
        );

        let initial = (ctrl.want_workers.load(Ordering::Acquire) as usize).clamp(1, MAX_WORKERS);
        let mut spawned = 0usize;
        for idx in 0..initial {
            if !spawn_worker(ctrl_addr, idx) {
                ctrl.spawn_capped.store(1, Ordering::Release);
                break;
            }
            spawned += 1;
        }
        if spawned == 0 {
            ctrl.ready.store(3, Ordering::SeqCst);
            futex_wake(&ctrl.ready, i32::MAX as u32);
            exit_current_thread(3);
        }
        ctrl.worker_count.store(spawned as u32, Ordering::Release);

        ctrl.ready.store(1, Ordering::SeqCst);
        futex_wake(&ctrl.ready, i32::MAX as u32);

        loop {
            if ctrl.shutdown.load(Ordering::Acquire) != 0 {
                for slot in ctrl.slots.iter().take(spawned) {
                    unsafe {
                        *slot.req_kind.get() = REQ_SHUTDOWN;
                    }
                    slot.req_seq.fetch_add(1, Ordering::SeqCst);
                    futex_wake(&slot.req_seq, 1);
                }
                exit_current_thread(0);
            }
            let want = (ctrl.want_workers.load(Ordering::Acquire) as usize).min(MAX_WORKERS);
            if spawned < want {
                while spawned < want {
                    if !spawn_worker(ctrl_addr, spawned) {
                        ctrl.spawn_capped.store(1, Ordering::Release);
                        break;
                    }
                    spawned += 1;
                }
                ctrl.worker_count.store(spawned as u32, Ordering::Release);
                futex_wake(&ctrl.worker_count, i32::MAX as u32);
            }
            futex_wait(&ctrl.want_workers, want as u32);
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use imp::{__scarf_static_trampoline, run_static_main};

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub fn run_static_main() -> ! {
    panic!("scarf static-pie runtime is only supported on linux/x86_64 and linux/aarch64");
}
