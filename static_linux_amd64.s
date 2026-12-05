//go:build linux && scarf_static && amd64

#include "textflag.h"

// func cloneStartThread(flags, childSP, entryAddr, childTidPtr uintptr) int64
TEXT ·cloneStartThread(SB), NOSPLIT, $24-40
	// Block all blockable signals on the parent thread BEFORE clone so the
	// child thread inherits a fully masked signal set from instruction 0
	// (eliminating any window where a Go signal handler could run on the raw
	// child before musl initializes TLS).
	MOVQ $-1, 0(SP)          // newset = all blockable signals
	MOVQ $14, AX             // SYS_rt_sigprocmask
	MOVQ $2, DI              // SIG_SETMASK
	LEAQ 0(SP), SI           // &newset
	LEAQ 8(SP), DX           // &oldset
	MOVQ $8, R10             // sigsetsize = 8
	SYSCALL

	MOVQ flags+0(FP), DI
	MOVQ childSP+8(FP), SI
	MOVQ entryAddr+16(FP), R9
	MOVQ childTidPtr+24(FP), R10 // ctid (CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID)
	XORL DX, DX                  // ptid = NULL
	XORL R8, R8                  // newtls = 0
	MOVQ $56, AX                 // SYS_clone
	SYSCALL
	TESTQ AX, AX
	JZ child

	// Parent: restore original signal mask and return child TID or -errno.
	MOVQ AX, 16(SP)
	MOVQ $14, AX             // SYS_rt_sigprocmask
	MOVQ $2, DI              // SIG_SETMASK
	LEAQ 8(SP), SI           // &oldset
	XORL DX, DX
	MOVQ $8, R10
	SYSCALL
	MOVQ 16(SP), AX
	MOVQ AX, ret+32(FP)
	RET

child:
	XORL BP, BP
	XORL DX, DX // SysV ABI: RDX = rtld_fini = NULL
	JMP R9

// func cpuPause()
TEXT ·cpuPause(SB), NOSPLIT, $0-0
	PAUSE
	RET
