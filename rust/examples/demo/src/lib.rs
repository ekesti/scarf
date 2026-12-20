pub mod extra;

#[scarf::bridge]
pub mod demo {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use scarf::OwnedBytes;

    static ACTIVE_FUTURES: AtomicU64 = AtomicU64::new(0);

    struct ActiveGuard;

    impl ActiveGuard {
        fn new() -> Self {
            ACTIVE_FUTURES.fetch_add(1, Ordering::SeqCst);
            Self
        }
    }

    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            ACTIVE_FUTURES.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct SleepState {
        done: bool,
        waker: Option<Waker>,
    }

    struct SleepFuture {
        duration: Duration,
        started: bool,
        state: Arc<Mutex<SleepState>>,
    }

    fn sleep_ms(ms: u64) -> SleepFuture {
        SleepFuture {
            duration: Duration::from_millis(ms),
            started: false,
            state: Arc::new(Mutex::new(SleepState {
                done: ms == 0,
                waker: None,
            })),
        }
    }

    impl Future for SleepFuture {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            {
                let mut st = self.state.lock().unwrap();
                if st.done {
                    return Poll::Ready(());
                }
                st.waker = Some(cx.waker().clone());
            }
            if !self.started {
                self.started = true;
                let duration = self.duration;
                let state = Arc::clone(&self.state);
                std::thread::spawn(move || {
                    std::thread::sleep(duration);
                    let waker = {
                        let mut guard = state.lock().unwrap();
                        guard.done = true;
                        guard.waker.take()
                    };
                    if let Some(w) = waker {
                        w.wake();
                    }
                });
            }
            Poll::Pending
        }
    }

    #[scarf(pod)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Vec2 {
        pub x: f32,
        pub y: f32,
    }

    #[scarf(pod)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Rect {
        pub origin: Vec2,
        pub size: Vec2,
        pub flags: u32,
    }

    #[scarf(record)]
    #[derive(Clone, Debug, PartialEq)]
    pub struct Profile {
        pub name: String,
        pub scores: Vec<f64>,
        pub note: Option<String>,
        pub bounds: Rect,
    }

    #[scarf(export)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Shape {
        Empty,
        Circle(f64),
        Box { width: f64, height: f64 },
    }

    #[scarf(export)]
    #[derive(Clone, Debug, PartialEq)]
    pub enum MathError {
        DivisionByZero,
        NegativeInput { value: f64 },
    }

    #[scarf(callback)]
    pub trait ProgressListener: Send + Sync {
        fn on_step(&self, step: u32, label: &str) -> bool;
        fn transform_blob(&self, data: &[u8]) -> Vec<u8>;
    }

    #[scarf(callback)]
    pub trait KeyResolver: Send + Sync {
        fn resolve(&self, key: &str) -> Result<String, MathError>;
        fn validate(&self, key: &str) -> Result<(), String>;
    }

    #[scarf(object)]
    pub struct Counter {
        val: AtomicI64,
    }

    impl Counter {
        #[scarf(export)]
        pub fn new(initial: i64) -> Self {
            Self {
                val: AtomicI64::new(initial),
            }
        }

        #[scarf(export)]
        pub fn add(&self, delta: i64) -> i64 {
            self.val.fetch_add(delta, Ordering::SeqCst) + delta
        }

        #[scarf(export)]
        pub fn get(&self) -> i64 {
            self.val.load(Ordering::SeqCst)
        }

        #[scarf(export)]
        pub fn merge_from(&self, other: &Self) -> i64 {
            let v = other.get();
            self.add(v)
        }

        #[scarf(export)]
        pub async fn add_async(&self, delta: i64, delay_ms: u64) -> i64 {
            sleep_ms(delay_ms).await;
            self.add(delta)
        }

        #[scarf(export)]
        pub fn steps(&self, count: u32) -> impl Iterator<Item = i64> + Send + 'static {
            let start = self.get();
            (0..i64::from(count)).map(move |i| start + i)
        }

        #[scarf(export)]
        pub fn stream_counts(&self, count: u32, delay_ms: u64) -> scarf::Stream<i64> {
            let start = self.get();
            scarf::stream(move |tx| async move {
                let _guard = ActiveGuard::new();
                for i in 0..i64::from(count) {
                    if delay_ms > 0 {
                        sleep_ms(delay_ms).await;
                    }
                    tx.send(start + i).await;
                }
            })
        }
    }

    #[scarf(export)]
    pub fn add_f64(a: f64, b: f64) -> f64 {
        a + b
    }

    #[scarf(export)]
    pub fn sum_pod(points: &[Vec2]) -> f64 {
        points.iter().fold(0.0, |acc, p| {
            acc + f64::from(p.x) * f64::from(p.x) + f64::from(p.y) * f64::from(p.y)
        })
    }

    #[scarf(export)]
    pub fn scale_pod_in_place(points: &mut [Vec2], factor: f32) {
        for p in points {
            p.x *= factor;
            p.y *= factor;
        }
    }

    #[scarf(export)]
    pub fn xor_into(src: &[u8], key: u8, dst: &mut [u8]) -> Result<usize, String> {
        if dst.len() < src.len() {
            return Err(format!(
                "dst too small: need {}, got {}",
                src.len(),
                dst.len()
            ));
        }
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d = s ^ key;
        }
        Ok(src.len())
    }

    /// Writes `count` pattern bytes into `dst` when `dst.len() >= count`.
    /// Always returns `count` so callers can resize and retry.
    #[scarf(export)]
    pub fn fill_pattern_into(count: usize, dst: &mut [u8]) -> usize {
        if dst.len() >= count {
            for (i, b) in dst[..count].iter_mut().enumerate() {
                *b = (i % 251) as u8;
            }
        }
        count
    }

    #[scarf(export)]
    pub fn make_owned_gradient(len: usize) -> OwnedBytes {
        let mut v = Vec::with_capacity(len);
        for i in 0..len {
            v.push((i % 251) as u8);
        }
        OwnedBytes::new(v)
    }

    #[scarf(export)]
    pub fn echo_profile(profile: Profile) -> Profile {
        profile
    }

    #[scarf(export)]
    pub fn shape_area(shape: Shape) -> f64 {
        match shape {
            Shape::Empty => 0.0,
            Shape::Circle(r) => std::f64::consts::PI * r * r,
            Shape::Box { width, height } => width * height,
        }
    }

    #[scarf(export)]
    pub fn make_shape(kind: u32, a: f64, b: f64) -> Shape {
        match kind {
            1 => Shape::Circle(a),
            2 => Shape::Box {
                width: a,
                height: b,
            },
            _ => Shape::Empty,
        }
    }

    #[scarf(export)]
    pub fn safe_div(a: f64, b: f64) -> Result<f64, MathError> {
        if b == 0.0 {
            return Err(MathError::DivisionByZero);
        }
        if a < 0.0 {
            return Err(MathError::NegativeInput { value: a });
        }
        Ok(a / b)
    }

    #[scarf(export)]
    pub fn greet(name: &str) -> String {
        format!("hello, {name}!")
    }

    #[scarf(export)]
    pub fn trigger_panic(msg: &str) -> Result<i32, String> {
        panic!("intentional panic: {msg}");
    }

    #[scarf(export)]
    pub fn run_with_borrowed_callback(steps: u32, listener: &dyn ProgressListener) -> u32 {
        let mut done = 0;
        for step in 1..=steps {
            let label = format!("step-{step}");
            if !listener.on_step(step, &label) {
                break;
            }
            done += 1;
        }
        done
    }

    #[scarf(export)]
    pub fn transform_via_callback(data: &[u8], listener: &dyn ProgressListener) -> Vec<u8> {
        listener.transform_blob(data)
    }

    #[scarf(export)]
    pub fn resolve_key(key: &str, resolver: &dyn KeyResolver) -> Result<String, MathError> {
        resolver.resolve(key)
    }

    #[scarf(export)]
    pub fn validate_key(key: &str, resolver: &dyn KeyResolver) -> Result<(), String> {
        resolver.validate(key)
    }

    #[scarf(export)]
    pub fn run_on_worker_thread(steps: u32, listener: Box<dyn ProgressListener>) -> u32 {
        std::thread::spawn(move || {
            let mut done = 0;
            for step in 1..=steps {
                if !listener.on_step(step, "worker") {
                    break;
                }
                done += 1;
            }
            done
        })
        .join()
        .unwrap_or(0)
    }

    #[scarf(export)]
    pub fn active_async_futures() -> u64 {
        ACTIVE_FUTURES.load(Ordering::SeqCst)
    }

    #[scarf(export)]
    pub async fn compute_async(steps: u32, delay_ms: u64) -> Result<u64, String> {
        let _guard = ActiveGuard::new();
        let mut sum = 0u64;
        for i in 1..=steps {
            sleep_ms(delay_ms).await;
            sum += u64::from(i);
        }
        Ok(sum)
    }

    #[scarf(export)]
    pub async fn compute_async_owned_bytes(
        len: usize,
        delay_ms: u64,
    ) -> Result<OwnedBytes, String> {
        let _guard = ActiveGuard::new();
        sleep_ms(delay_ms).await;
        Ok(make_owned_gradient(len))
    }

    #[scarf(export)]
    pub async fn async_with_listener(
        steps: u32,
        delay_ms: u64,
        listener: Box<dyn ProgressListener>,
    ) -> Result<u32, String> {
        let _guard = ActiveGuard::new();
        let mut done = 0;
        for step in 1..=steps {
            sleep_ms(delay_ms).await;
            if !listener.on_step(step, "async-step") {
                break;
            }
            done += 1;
        }
        Ok(done)
    }

    #[scarf(export)]
    pub async fn async_panic(msg: String) -> Result<u32, String> {
        sleep_ms(1).await;
        panic!("async boom: {msg}");
    }

    #[scarf(export)]
    pub fn count_up(n: u32) -> impl Iterator<Item = u32> + Send + 'static {
        let guard = ActiveGuard::new();
        (0..n).inspect(move |_| {
            let _keep = &guard;
        })
    }

    #[scarf(export)]
    pub fn boxed_labels(prefix: String, n: u32) -> Box<dyn Iterator<Item = String> + Send> {
        Box::new((0..n).map(move |i| format!("{prefix}-{i}")))
    }

    #[scarf(export)]
    pub fn iter_safe_divs(
        numerators: Vec<f64>,
        divisor: f64,
    ) -> impl Iterator<Item = Result<f64, MathError>> + Send + 'static {
        numerators.into_iter().map(move |a| safe_div(a, divisor))
    }

    #[scarf(export)]
    pub fn iter_chunks(
        chunk_len: usize,
        count: u32,
    ) -> impl Iterator<Item = OwnedBytes> + Send + 'static {
        (0..count).map(move |idx| {
            let fill = (idx % 251) as u8;
            OwnedBytes::new(vec![fill; chunk_len])
        })
    }

    #[scarf(export)]
    pub fn iter_panic(panic_at: u32) -> impl Iterator<Item = u32> + Send + 'static {
        (0..).inspect(move |&i| {
            assert!(i != panic_at, "iter boom at {i}");
        })
    }

    #[scarf(export)]
    pub fn stream_numbers(count: u32, delay_ms: u64) -> scarf::Stream<u32> {
        scarf::stream(move |tx| async move {
            let _guard = ActiveGuard::new();
            for i in 0..count {
                if delay_ms > 0 {
                    sleep_ms(delay_ms).await;
                }
                tx.send(i).await;
            }
        })
    }

    #[scarf(export)]
    pub fn stream_results(
        count: u32,
        fail_at: u32,
        delay_ms: u64,
    ) -> scarf::Stream<Result<String, MathError>> {
        scarf::stream(move |tx| async move {
            let _guard = ActiveGuard::new();
            for i in 0..count {
                if delay_ms > 0 {
                    sleep_ms(delay_ms).await;
                }
                if i == fail_at {
                    tx.send(Err(MathError::DivisionByZero)).await;
                } else {
                    tx.send(Ok(format!("item-{i}"))).await;
                }
            }
        })
    }

    #[scarf(export)]
    pub fn stream_panic(panic_at: u32) -> scarf::Stream<u32> {
        scarf::stream(move |tx| async move {
            let _guard = ActiveGuard::new();
            for i in 0.. {
                assert!(i != panic_at, "stream boom at {i}");
                tx.send(i).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::demo::{Counter, MathError, add_f64, safe_div};

    #[test]
    fn rust_side_works_natively() {
        assert_eq!(add_f64(1.5, 2.5), 4.0);
        let c = Counter::new(10);
        assert_eq!(c.add(5), 15);
        assert_eq!(safe_div(10.0, 0.0), Err(MathError::DivisionByZero));
    }
}
