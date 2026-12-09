//! FORK-owned: orders Queue fetches so one that started earlier never overwrites the result
//! of one that started later.

use std::{
    future::Future,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::Result;
use parking_lot::RwLock;
use rspotify::model::CurrentUserQueue;

use super::PlayerState;

/// Start numbers of Queue fetches, and the latest one whose result was stored.
#[derive(Debug, Default)]
pub struct QueueFetchOrder {
    started: AtomicU64,
    stored: Option<u64>,
}

/// The start number of one Queue fetch.
#[derive(Debug, Clone, Copy)]
pub struct QueueFetchTicket(u64);

impl QueueFetchOrder {
    /// Takes the next start number; call it when the fetch starts.
    pub fn start(&self) -> QueueFetchTicket {
        QueueFetchTicket(self.started.fetch_add(1, Ordering::Relaxed))
    }

    /// Whether the result of the fetch `ticket` may be stored: only if no fetch that started
    /// later has been stored. Records it as stored if so.
    pub fn accept(&mut self, ticket: QueueFetchTicket) -> bool {
        if self.stored.is_some_and(|stored| stored > ticket.0) {
            return false;
        }
        self.stored = Some(ticket.0);
        true
    }
}

/// Runs `fetch` and stores the Queue it returns in `player`, unless a fetch that started
/// later was stored first. Returns the fetched Queue either way.
pub async fn fetch_queue(
    player: &RwLock<PlayerState>,
    fetch: impl Future<Output = Result<CurrentUserQueue>>,
) -> Result<CurrentUserQueue> {
    let ticket = player.read().queue_fetches.start();
    let queue = fetch.await?;
    let mut player = player.write();
    if player.queue_fetches.accept(ticket) {
        player.queue = Some(queue.clone());
    }
    Ok(queue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetch_finishing_after_a_later_one_is_dropped() {
        let mut order = QueueFetchOrder::default();
        let earlier = order.start();
        let later = order.start();

        assert!(order.accept(later));
        assert!(!order.accept(earlier));
    }

    #[test]
    fn fetches_finishing_in_start_order_are_all_stored() {
        let mut order = QueueFetchOrder::default();
        let first = order.start();
        let second = order.start();

        assert!(order.accept(first));
        assert!(order.accept(second));
    }

    fn queue_playing(name: &str) -> CurrentUserQueue {
        CurrentUserQueue {
            currently_playing: Some(crate::state::test_support::track(name, None)),
            queue: vec![],
        }
    }

    fn stored_name(player: &RwLock<PlayerState>) -> Option<String> {
        match player.read().queue.as_ref()?.currently_playing.as_ref()? {
            rspotify::model::PlayableItem::Track(track) => Some(track.name.clone()),
            _ => None,
        }
    }

    #[tokio::test]
    async fn an_older_fetch_finishing_last_keeps_the_newer_queue() {
        let player = RwLock::new(PlayerState::default());
        let (older_done, older_result) = tokio::sync::oneshot::channel();
        let older = fetch_queue(&player, async { Ok(older_result.await?) });
        let newer = fetch_queue(&player, async { Ok(queue_playing("newer")) });
        // Start the older fetch first, so it takes the lower start number.
        let mut older = Box::pin(older);
        assert!(futures::poll!(older.as_mut()).is_pending());

        newer.await.expect("newer fetch");
        older_done.send(queue_playing("older")).unwrap();
        let older = older.await.expect("older fetch");

        assert_eq!(stored_name(&player).as_deref(), Some("newer"));
        // The caller still gets what it fetched.
        assert!(older.currently_playing.is_some());
    }

    #[tokio::test]
    async fn a_failed_fetch_stores_nothing() {
        let player = RwLock::new(PlayerState::default());

        assert!(fetch_queue(&player, async { anyhow::bail!("offline") })
            .await
            .is_err());
        assert!(player.read().queue.is_none());
    }
}
