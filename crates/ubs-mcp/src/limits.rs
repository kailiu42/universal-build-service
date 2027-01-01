use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const WINDOW: Duration = Duration::from_secs(60);
const SOURCE_REQUESTS: u32 = 240;
const PROCESS_IN_FLIGHT: usize = 128;
const MAX_KEYS: usize = 4096;

pub(crate) struct Limits {
    pending: Arc<Semaphore>,
    sources: Mutex<HashMap<Option<IpAddr>, Bucket>>,
}

impl Limits {
    pub(crate) fn new() -> Self {
        Self {
            pending: Arc::new(Semaphore::new(PROCESS_IN_FLIGHT)),
            sources: Mutex::default(),
        }
    }

    pub(crate) fn enter(&self, source: Option<IpAddr>) -> Result<OwnedSemaphorePermit, u64> {
        let pending = self
            .pending
            .clone()
            .try_acquire_owned()
            .map_err(|_| 1_u64)?;
        let mut sources = self
            .sources
            .lock()
            .expect("MCP source accounting must not panic while locked");
        let now = Instant::now();
        if sources.len() == MAX_KEYS && !sources.contains_key(&source) {
            sources.retain(|_, bucket| bucket.reset > now);
            if sources.len() == MAX_KEYS {
                return Err(1);
            }
        }
        sources
            .entry(source)
            .or_insert_with(|| Bucket::new(now))
            .charge(now)?;
        Ok(pending)
    }
}

struct Bucket {
    reset: Instant,
    used: u32,
}

impl Bucket {
    fn new(now: Instant) -> Self {
        Self {
            reset: now + WINDOW,
            used: 0,
        }
    }

    fn charge(&mut self, now: Instant) -> Result<(), u64> {
        if now >= self.reset {
            *self = Self::new(now);
        }
        if self.used >= SOURCE_REQUESTS {
            let delay = self.reset - now;
            return Err(delay.as_secs() + u64::from(delay.subsec_nanos() != 0));
        }
        self.used += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_budget_resets_and_rounds_up_retry_after() {
        let now = Instant::now();
        let mut bucket = Bucket::new(now);
        for _ in 0..SOURCE_REQUESTS {
            bucket.charge(now).expect("call within source budget");
        }
        assert_eq!(
            bucket.charge(now + WINDOW - Duration::from_millis(1)),
            Err(1)
        );
        assert_eq!(bucket.charge(now + WINDOW), Ok(()));
    }
}
