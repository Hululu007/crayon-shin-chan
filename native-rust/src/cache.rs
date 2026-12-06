use anyhow::{Result, bail};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const DEFAULT_BYTE_CAPACITY: usize = 32 * 1024 * 1024;

type Task = Shared<BoxFuture<'static, std::result::Result<Value, Arc<str>>>>;
struct Pending {
    id: u64,
    task: Task,
    waiters: usize,
}
struct Waiter<'a> {
    cache: &'a Cache,
    key: String,
    id: u64,
}
impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let abandoned = {
            let mut state = self.cache.state.lock().expect("cache lock");
            if let Some(entry) = state.pending.get_mut(&self.key)
                && entry.id == self.id
            {
                entry.waiters -= 1;
                if entry.waiters == 0 {
                    state.pending.remove(&self.key)
                } else {
                    None
                }
            } else {
                None
            }
        };
        // 请求可能包含另一层合并请求，须在解锁后析构。
        drop(abandoned);
    }
}
struct Entry {
    at: Instant,
    ttl: Duration,
    value: Value,
    bytes: usize,
    order: u64,
}
#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    pending: HashMap<String, Pending>,
    bytes: usize,
    generation: u64,
    order: u64,
}

pub struct Cache {
    state: Mutex<State>,
    next: AtomicU64,
    byte_capacity: usize,
}

impl Default for Cache {
    fn default() -> Self {
        Self::with_byte_capacity(DEFAULT_BYTE_CAPACITY)
    }
}

impl Cache {
    /// Byte accounting covers UTF-8 keys and serialized JSON, not allocator overhead.
    pub fn with_byte_capacity(byte_capacity: usize) -> Self {
        Self {
            state: Mutex::new(State::default()),
            next: AtomicU64::new(0),
            byte_capacity,
        }
    }

    pub fn bytes(&self) -> usize {
        let mut state = self.state.lock().expect("cache lock");
        state.expire(Instant::now());
        state.bytes
    }

    pub fn generation(&self) -> u64 {
        self.state.lock().expect("cache lock").generation
    }

    pub fn read(&self, key: &str) -> Option<Value> {
        let mut state = self.state.lock().expect("cache lock");
        if state
            .entries
            .get(key)
            .is_some_and(|v| v.at.elapsed() < v.ttl)
        {
            return state.entries.get(key).map(|v| v.value.clone());
        }
        state.remove(key);
        None
    }

    pub fn insert(&self, key: String, value: Value, ttl: Duration, capacity: usize) {
        let mut state = self.state.lock().expect("cache lock");
        self.insert_locked(&mut state, key, value, ttl, capacity);
    }

    /// Async producers capture generation before fetching to prevent stale refill.
    pub fn insert_if_generation(
        &self,
        generation: u64,
        key: String,
        value: Value,
        ttl: Duration,
        capacity: usize,
    ) -> bool {
        let mut state = self.state.lock().expect("cache lock");
        if state.generation != generation {
            return false;
        }
        self.insert_locked(&mut state, key, value, ttl, capacity)
    }

    fn insert_locked(
        &self,
        state: &mut State,
        key: String,
        value: Value,
        ttl: Duration,
        capacity: usize,
    ) -> bool {
        let now = Instant::now();
        state.expire(now);
        state.remove(&key);
        if capacity == 0 {
            state.entries.clear();
            state.bytes = 0;
            return false;
        }
        let mut bytes = ByteCount(key.len());
        // Value serialization cannot fail with this infallible counting writer.
        if ttl.is_zero()
            || serde_json::to_writer(&mut bytes, &value).is_err()
            || bytes.0 > self.byte_capacity
        {
            return false;
        }
        while state.entries.len() >= capacity || state.bytes > self.byte_capacity - bytes.0 {
            let Some(oldest) = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.order)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            state.remove(&oldest);
        }
        let order = state.order;
        state.order = state.order.wrapping_add(1);
        state.bytes += bytes.0;
        state.entries.insert(
            key,
            Entry {
                at: now,
                ttl,
                value,
                bytes: bytes.0,
                order,
            },
        );
        true
    }

    pub fn clear(&self) {
        let pending = {
            let mut state = self.state.lock().expect("cache lock");
            state.generation = state.generation.wrapping_add(1);
            state.entries.clear();
            state.bytes = 0;
            std::mem::take(&mut state.pending)
        };
        // Old callers may finish, but later callers must create a fresh request.
        // Drop after unlocking because a request can own another Waiter.
        drop(pending);
    }

    pub async fn coalesce(
        &self,
        key: String,
        fetch: impl Future<Output = Result<Value>> + Send + 'static,
    ) -> Result<Value> {
        let mut fetch = Some(fetch);
        let (id, task) = {
            let mut state = self.state.lock().expect("cache lock");
            let entry = state.pending.entry(key.clone()).or_insert_with(|| {
                let id = self.next.fetch_add(1, Ordering::AcqRel);
                let fetch = fetch.take().expect("new shared request");
                let task =
                    async move { fetch.await.map_err(|e| Arc::<str>::from(format!("{e:#}"))) }
                        .boxed()
                        .shared();
                Pending {
                    id,
                    task,
                    waiters: 0,
                }
            });
            entry.waiters += 1;
            (entry.id, entry.task.clone())
        };
        drop(fetch);
        // 资源重启和切页会丢弃 future；最后一个等待者负责释放共享请求。
        let _waiter = Waiter {
            cache: self,
            key,
            id,
        };
        let result = task.await;
        result.map_err(|e| anyhow::anyhow!(e.to_string()))
    }

    /// Cancels this subscriber only; `fetch` must not capture its cancel token.
    /// The last subscriber leaving drops the shared future and its resources.
    pub async fn coalesce_cancellable(
        &self,
        key: String,
        fetch: impl Future<Output = Result<Value>> + Send + 'static,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("请求已取消"),
            result = self.coalesce(key, fetch) => result,
        }
    }
}

impl State {
    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes;
        }
    }

    fn expire(&mut self, now: Instant) {
        self.entries.retain(|_, entry| {
            if now.duration_since(entry.at) < entry.ttl {
                true
            } else {
                self.bytes -= entry.bytes;
                false
            }
        });
    }
}

struct ByteCount(usize);

impl Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
