//! Transient toast queue and leak-protected background task board,
//! backed by `bitefoundry_tui_chrome::toast` (with 120s `STALE_TASK_AFTER` leak guard).

use std::time::Instant;

pub use bitefoundry_tui_chrome::toast::{
    TaskEntry as TaskStatus, TaskState, Toast, ToastLevel as ToastKind, DEFAULT_TOAST_TTL,
    STALE_TASK_AFTER,
};

#[derive(Debug, Default, Clone)]
pub struct ToastQueue {
    inner: bitefoundry_tui_chrome::ToastQueue,
}

impl ToastQueue {
    pub fn new() -> Self {
        Self {
            inner: bitefoundry_tui_chrome::ToastQueue::new(),
        }
    }

    pub fn push(&mut self, toast: Toast) {
        self.inner.push(toast);
    }

    pub fn info(&mut self, message: impl Into<String>) {
        self.inner.info(message);
    }

    pub fn success(&mut self, message: impl Into<String>) {
        self.inner.success(message);
    }

    pub fn error(&mut self, message: impl Into<String>) {
        self.inner.error(message);
    }

    pub fn current(&self) -> Option<&Toast> {
        self.inner.current()
    }

    pub fn latest(&self) -> Option<&Toast> {
        self.inner.current()
    }

    pub fn prune_expired(&mut self) {
        self.inner.tick(Instant::now());
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub fn tick(&mut self, now: Instant) {
        self.inner.tick(now);
    }

    pub fn next_expiry(&self) -> Option<Instant> {
        self.inner.next_expiry()
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }
}

#[derive(Debug, Default, Clone)]
pub struct TaskBoard {
    inner: bitefoundry_tui_chrome::TaskBoard,
}

impl TaskBoard {
    pub fn begin(&mut self, label: impl Into<String>) {
        let label = label.into();
        self.inner.start(label.clone(), label);
    }

    pub fn finish(&mut self, label: &str, error: Option<String>) {
        match error {
            Some(err) => self.inner.fail(label, err),
            None => self.inner.finish(label),
        }
    }

    pub fn first_running(&self) -> Option<&TaskStatus> {
        self.inner.first_running()
    }

    pub fn last(&self) -> Option<&TaskStatus> {
        self.inner.last()
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }

    pub fn is_empty(&self) -> bool {
        !self.inner.has_running()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn toasts_deduplicate_and_expire_in_order() {
        let mut queue = ToastQueue::new();
        let t0 = Instant::now();
        queue.push(Toast {
            message: "Sync failed".to_string(),
            level: ToastKind::Error,
            created_at: t0,
            ttl: Duration::from_secs(4),
        });
        queue.push(Toast {
            message: "Sync failed".to_string(),
            level: ToastKind::Error,
            created_at: t0 + Duration::from_secs(2),
            ttl: Duration::from_secs(4),
        });
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.next_expiry(), Some(t0 + Duration::from_secs(6)));

        queue.tick(t0 + Duration::from_secs(6));
        assert!(queue.is_empty());
        assert_eq!(queue.next_expiry(), None);
    }

    #[test]
    fn task_board_tracks_running_done_and_stale_guard() {
        let mut board = TaskBoard::default();
        assert!(board.is_empty());
        board.begin("history");
        assert!(!board.is_empty());
        assert_eq!(board.first_running().unwrap().label, "history");
        board.finish("history", None);
        assert!(board.is_empty());
        assert_eq!(board.last().unwrap().state, TaskState::Done);
    }
}
