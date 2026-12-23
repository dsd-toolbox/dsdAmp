//! The threads behind [`crate::Controls`]: one follows the core's events, one reaches the
//! desktop, which can take any time at all and must hold up neither the events nor the front
//! end.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dsdamp_control::{Event, State};

#[cfg(target_os = "linux")]
use crate::linux::Published;
use crate::model::{Model, Request};
#[cfg(windows)]
use crate::windows::Published;
use crate::{Action, Player};

/// How soon the event thread notices that the controls were dropped while nothing happens.
const NOTICE: Duration = Duration::from_secs(1);

/// What the desktop's requests reach, from whatever thread they come on.
pub struct Shared {
    pub player: Player,
    model: Mutex<Model>,
    act: Box<dyn Fn(Action) + Send + Sync>,
    closed: AtomicBool,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").field("player", &self.player).finish_non_exhaustive()
    }
}

impl Shared {
    pub fn model(&self) -> MutexGuard<'_, Model> {
        lock(&self.model)
    }

    pub fn request(&self, request: Request) {
        // The lock is gone before the front end hears of it.
        let actions = self.model().request(request, Instant::now());
        actions.into_iter().for_each(|a| self.act(a));
    }

    pub fn act(&self, action: Action) {
        if !self.closed.load(Ordering::Acquire) {
            (self.act)(action);
        }
    }
}

type Slot = Arc<Mutex<Option<Published>>>;

/// The running threads. Dropping it closes the connection to the desktop, waits for nothing,
/// and leaves the threads to end by themselves.
#[derive(Debug)]
pub struct Running {
    shared: Arc<Shared>,
    slot: Slot,
}

impl Running {
    /// `address` is the session bus to use instead of the desktop's own, for tests.
    pub fn start(
        player: Player,
        state: State,
        events: Receiver<Event>,
        act: Box<dyn Fn(Action) + Send + Sync>,
        address: Option<String>,
    ) -> crate::Result<Running> {
        let shared = Arc::new(Shared {
            player,
            model: Mutex::new(Model::new(state, Instant::now())),
            act,
            closed: AtomicBool::new(false),
        });
        let slot = Slot::default();
        // Dropped on an early return, which ends whichever thread did start.
        let running = Running { shared: shared.clone(), slot: slot.clone() };
        let spawn = |name: &str| std::thread::Builder::new().name(name.to_owned());
        {
            let (shared, slot) = (shared.clone(), slot.clone());
            spawn("dsdamp-media").spawn(move || follow(&shared, &slot, &events))?;
        }
        spawn("dsdamp-media-connect").spawn(move || {
            // No desktop to talk to: no media keys, as the crate's documentation says.
            if let Ok(published) = Published::connect(&shared, address.as_deref()) {
                let mut slot = lock(&slot);
                if shared.closed.load(Ordering::Acquire) {
                    published.close();
                } else {
                    *slot = Some(published);
                }
            }
        })?;
        Ok(running)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        close(&self.shared, &self.slot);
    }
}

fn close(shared: &Shared, slot: &Slot) {
    let mut slot = lock(slot);
    shared.closed.store(true, Ordering::Release);
    if let Some(published) = slot.take() {
        published.close();
    }
}

fn follow(shared: &Shared, slot: &Slot, events: &Receiver<Event>) {
    while !shared.closed.load(Ordering::Acquire) {
        let event = match events.recv_timeout(NOTICE) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let change = shared.model().event(event, Instant::now());
        // A desktop that is not there yet reads the model when it is. The slot is free again
        // before anything is sent, so a stuck desktop can't hold up `close`.
        let published = lock(slot).clone();
        if let (Some(change), Some(published)) = (change, published) {
            published.update(shared, &change);
        }
    }
    // The session ended: nothing is left to control.
    close(shared, slot);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
