//! 桌面与 MCP 共享的有界计算槽与 FIFO 排队调度。取消为协作式，库调用返回前不会释放槽位。
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
struct Context {
    state: Arc<AtomicU8>,
    deadline: Instant,
}
thread_local! {
    static CURRENT: RefCell<Option<Context>> = const { RefCell::new(None) };
    static TICK: Cell<u32> = const { Cell::new(0) };
}
pub fn checkpoint() -> Result<(), String> {
    CURRENT.with(|current| {
        let current = current.borrow();
        let Some(c) = current.as_ref() else {
            return Ok(());
        };
        let state = c.state.load(Ordering::Relaxed);
        if state == 2 {
            return Ok(());
        }
        if state == 1 {
            return Err("ANALYSIS_CANCELLED: 分析已取消".into());
        }
        let tick = TICK.with(|t| {
            let cur = t.get();
            t.set(cur.wrapping_add(1));
            cur
        });
        if (tick & 4095) == 0 && Instant::now() >= c.deadline {
            return Err("ANALYSIS_TIMEOUT: 分析超过时间预算".into());
        }
        Ok(())
    })
}
/// 原子提交边界：调用者完成所有可失败校验后，在最终状态锁内调用。
/// 取消与提交只有一方胜出；提交完成后不得再因迟到取消伪报失败。
pub fn commit_checkpoint() -> Result<(), String> {
    CURRENT.with(|current| {
        let current = current.borrow();
        let Some(context) = current.as_ref() else {
            return Ok(());
        };
        if context.state.load(Ordering::Acquire) == 2 {
            return Ok(());
        }
        if Instant::now() >= context.deadline {
            return Err("ANALYSIS_TIMEOUT: 分析超过时间预算".into());
        }
        match context
            .state
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) | Err(2) => Ok(()),
            _ => Err("ANALYSIS_CANCELLED: 分析已取消".into()),
        }
    })
}

struct Entry {
    context: Context,
}
struct Waiter {
    key: (String, String),
    cancelled: bool,
}
#[derive(Default)]
struct Inner {
    jobs: HashMap<(String, String), Entry>,
    waiters: VecDeque<Waiter>,
    early: HashMap<(String, String), Instant>,
}
struct RuntimeShared {
    inner: Mutex<Inner>,
    ready: Condvar,
}
impl Default for RuntimeShared {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            ready: Condvar::new(),
        }
    }
}
pub struct AnalysisRuntime {
    shared: Arc<RuntimeShared>,
    capacity: usize,
    timeout: Duration,
}
pub struct JobGuard {
    shared: Arc<RuntimeShared>,
    key: (String, String),
    context: Context,
}
pub fn global() -> &'static AnalysisRuntime {
    static RUNTIME: OnceLock<AnalysisRuntime> = OnceLock::new();
    RUNTIME.get_or_init(|| AnalysisRuntime::new(2, Duration::from_secs(120)))
}
impl AnalysisRuntime {
    pub(crate) fn new(capacity: usize, timeout: Duration) -> Self {
        Self {
            shared: Arc::default(),
            capacity,
            timeout,
        }
    }
    pub fn start(&self, owner: &str, job_id: &str) -> Result<JobGuard, String> {
        self.start_queued(owner, job_id, 0, Duration::ZERO)
    }
    pub fn start_queued(
        &self,
        owner: &str,
        job_id: &str,
        max_queue: usize,
        max_wait: Duration,
    ) -> Result<JobGuard, String> {
        if owner.is_empty() || job_id.is_empty() || owner.len() > 256 || job_id.len() > 256 {
            return Err("无效分析任务标识".into());
        }
        let key = (owner.to_owned(), job_id.to_owned());
        let mut inner = self
            .shared
            .inner
            .lock()
            .map_err(|_| "分析运行时不可用")?;
        inner.early.retain(|_, expiry| *expiry > Instant::now());
        if inner.jobs.contains_key(&key) || inner.waiters.iter().any(|w| w.key == key) {
            return Err("ANALYSIS_DUPLICATE: 任务标识正在使用".into());
        }
        if inner.early.remove(&key).is_some() {
            return Err("ANALYSIS_CANCELLED: 分析已取消".into());
        }
        if inner.jobs.len() >= self.capacity || !inner.waiters.is_empty() {
            if max_queue == 0 || max_wait.is_zero() {
                return Err("ANALYSIS_BUSY: 分析任务正在运行，请稍后重试".into());
            }
            if inner.waiters.len() >= max_queue {
                return Err("ANALYSIS_BUSY: 分析排队队列已满，请稍后重试".into());
            }
            let wait_deadline = Instant::now() + max_wait;
            inner.waiters.push_back(Waiter {
                key: key.clone(),
                cancelled: false,
            });
            loop {
                if let Some(pos) = inner.waiters.iter().position(|w| w.key == key) {
                    if inner.waiters[pos].cancelled {
                        inner.waiters.remove(pos);
                        self.shared.ready.notify_all();
                        return Err("ANALYSIS_CANCELLED: 分析已取消".into());
                    }
                    if pos == 0 && inner.jobs.len() < self.capacity {
                        inner.waiters.pop_front();
                        break;
                    }
                } else {
                    return Err("ANALYSIS_CANCELLED: 分析已取消".into());
                }
                let now = Instant::now();
                if now >= wait_deadline {
                    if let Some(pos) = inner.waiters.iter().position(|w| w.key == key) {
                        inner.waiters.remove(pos);
                    }
                    self.shared.ready.notify_all();
                    return Err("ANALYSIS_BUSY: 分析等待计算槽超时，请稍后重试".into());
                }
                let (guard, _) = self
                    .shared
                    .ready
                    .wait_timeout(inner, wait_deadline.saturating_duration_since(now))
                    .map_err(|_| "分析运行时不可用")?;
                inner = guard;
            }
        }
        let context = Context {
            state: Arc::new(AtomicU8::new(0)),
            deadline: Instant::now() + self.timeout,
        };
        inner.jobs.insert(
            key.clone(),
            Entry {
                context: context.clone(),
            },
        );
        Ok(JobGuard {
            shared: self.shared.clone(),
            key,
            context,
        })
    }
    pub fn cancel(&self, owner: &str, job_id: &str) -> bool {
        if owner.is_empty() || job_id.is_empty() || owner.len() > 256 || job_id.len() > 256 {
            return false;
        }
        let Ok(mut inner) = self.shared.inner.lock() else {
            return false;
        };
        let key = (owner.to_owned(), job_id.to_owned());
        if let Some(job) = inner.jobs.get(&key) {
            return job
                .context
                .state
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
                || job.context.state.load(Ordering::Acquire) == 1;
        }
        if let Some(waiter) = inner.waiters.iter_mut().find(|w| w.key == key) {
            waiter.cancelled = true;
            self.shared.ready.notify_all();
            return true;
        }
        inner.early.retain(|_, expiry| *expiry > Instant::now());
        // 容纳 IPC 取消先于启动到达的竞态，不允许未启动 ID 无限占内存。
        if inner.early.len() >= 256 {
            return false;
        }
        inner
            .early
            .insert(key, Instant::now() + Duration::from_secs(30));
        true
    }
    pub fn cancel_owner(&self, owner: &str) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            for ((job_owner, _), job) in &inner.jobs {
                if job_owner == owner {
                    let _ = job
                        .context
                        .state
                        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
                }
            }
            let mut woke = false;
            for waiter in &mut inner.waiters {
                if waiter.key.0 == owner {
                    waiter.cancelled = true;
                    woke = true;
                }
            }
            if woke {
                self.shared.ready.notify_all();
            }
            inner.early.retain(|(job_owner, _), _| job_owner != owner);
        }
    }
    pub fn status_snapshot(&self) -> (usize, usize, usize) {
        let Ok(inner) = self.shared.inner.lock() else {
            return (0, 0, self.capacity);
        };
        (inner.jobs.len(), inner.waiters.len(), self.capacity)
    }
}
impl JobGuard {
    pub fn run<T>(self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        struct Restore(Option<Context>, u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.with(|c| *c.borrow_mut() = self.0.take());
                TICK.with(|t| t.set(self.1));
            }
        }
        let prev_tick = TICK.with(|t| t.replace(0));
        let _restore = Restore(
            CURRENT.with(|c| c.replace(Some(self.context.clone()))),
            prev_tick,
        );
        checkpoint()?;
        let result = f()?;
        TICK.with(|t| t.set(0));
        checkpoint()?;
        Ok(result)
    }
}
impl Drop for JobGuard {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.jobs.remove(&self.key);
            self.shared.ready.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_and_commit_have_one_winner() {
        let rt = AnalysisRuntime::new(1, Duration::from_secs(1));
        let job = rt.start("desktop", "cancel-first").unwrap();
        let mut mutated = false;
        let result = job.run(|| {
            assert!(rt.cancel("desktop", "cancel-first"));
            commit_checkpoint()?;
            mutated = true;
            Ok(())
        });
        assert!(result.unwrap_err().contains("CANCELLED"));
        assert!(!mutated);
        let job = rt.start("desktop", "commit-first").unwrap();
        job.run(|| {
            commit_checkpoint()?;
            mutated = true;
            assert!(!rt.cancel("desktop", "commit-first"));
            rt.cancel_owner("desktop");
            checkpoint()?;
            Ok(())
        })
        .unwrap();
        assert!(mutated);
        assert!(rt.shared.inner.lock().unwrap().jobs.is_empty());
    }
    #[test]
    fn shared_capacity_cancellation_and_ownership() {
        let rt = AnalysisRuntime::new(2, Duration::from_secs(1));
        let desktop = rt.start("desktop", "1").unwrap();
        let mcp = rt.start("session-1", "1").unwrap();
        assert!(rt.start("session-2", "1").is_err());
        assert!(rt.start("desktop", "1").is_err());
        rt.cancel_owner("session-1");
        assert!(
            rt.start("session-2", "1").is_err(),
            "取消请求不得提前释放仍在计算的槽"
        );
        assert!(mcp.run(|| Ok(())).unwrap_err().contains("CANCELLED"));
        assert!(desktop.run(|| { checkpoint()?; Ok(()) }).is_ok());
        assert!(rt.shared.inner.lock().unwrap().jobs.is_empty());
        assert!(rt.start("session-2", "1").is_ok());
    }
    #[test]
    fn early_cancel_deadline_and_panic_restore() {
        let rt = AnalysisRuntime::new(1, Duration::ZERO);
        assert!(rt.cancel("desktop", "early"));
        assert!(rt
            .start("desktop", "early")
            .err()
            .unwrap()
            .contains("CANCELLED"));
        assert!(rt
            .start("desktop", "late")
            .unwrap()
            .run(|| Ok(()))
            .unwrap_err()
            .contains("TIMEOUT"));
        assert!(checkpoint().is_ok());
        let rt = AnalysisRuntime::new(1, Duration::from_secs(1));
        let guard = rt.start("desktop", "panic").unwrap();
        assert!(std::panic::catch_unwind(|| guard.run::<()>(|| panic!("test"))).is_err());
        assert!(rt.shared.inner.lock().unwrap().jobs.is_empty());
        assert!(checkpoint().is_ok());
    }
    #[test]
    fn bounded_queue_waits_for_slot_and_supports_cancellation() {
        let rt = Arc::new(AnalysisRuntime::new(1, Duration::from_secs(5)));
        let active = rt.start("s1", "active").unwrap();
        let rt_wait = rt.clone();
        let handle = std::thread::spawn(move || {
            rt_wait.start_queued("s2", "queued", 4, Duration::from_secs(2))
        });
        std::thread::sleep(Duration::from_millis(30));
        let rt_cancel = rt.clone();
        let cancel_handle = std::thread::spawn(move || {
            rt_cancel.start_queued("s3", "to-cancel", 4, Duration::from_secs(2))
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(rt.cancel("s3", "to-cancel"));
        assert!(cancel_handle
            .join()
            .unwrap()
            .err()
            .unwrap()
            .contains("ANALYSIS_CANCELLED"));
        drop(active);
        let acquired = handle.join().unwrap().unwrap();
        drop(acquired);
        assert_eq!(rt.status_snapshot(), (0, 0, 1));
    }
}
