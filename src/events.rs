use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};

use crate::engine::UiEvent;

#[derive(Default)]
struct Queue {
    events: VecDeque<UiEvent>,
    skipped: usize,
    closed: bool,
}

#[derive(Clone)]
pub struct UiEventSender(Arc<Mutex<Queue>>);
pub struct UiEventReceiver(Arc<Mutex<Queue>>);

pub fn channel() -> (UiEventSender, UiEventReceiver) {
    let queue = Arc::new(Mutex::new(Queue::default()));
    (UiEventSender(queue.clone()), UiEventReceiver(queue))
}

impl UiEventSender {
    pub fn send(&self, event: UiEvent) -> Result<(), ()> {
        let mut queue = self.0.lock().map_err(|_| ())?;
        if queue.closed {
            return Err(());
        }
        if matches!(event, UiEvent::Actions(_)) {
            queue
                .events
                .retain(|previous| !matches!(previous, UiEvent::Actions(_)));
        }
        if queue.events.len() >= 1024 {
            let before = queue.events.len();
            let mut seen = BTreeSet::new();
            let mut logs = 0;
            let mut retained = VecDeque::new();
            while let Some(previous) = queue.events.pop_back() {
                let keep = match slot(&previous) {
                    Some(key) => seen.insert(key),
                    None => {
                        logs += 1;
                        logs <= 256
                    }
                };
                if keep {
                    retained.push_front(previous);
                }
            }
            queue.events = retained;
            queue.skipped += before - queue.events.len();
            if queue.events.len() >= 1024 {
                queue.events.pop_front();
                queue.skipped += 1;
            }
        }
        queue.events.push_back(event);
        Ok(())
    }
}

fn slot(event: &UiEvent) -> Option<String> {
    Some(match event {
        UiEvent::Log(_) => return None,
        UiEvent::Status { .. } => "status".into(),
        UiEvent::DeviceInfo(_) => "device".into(),
        UiEvent::DeviceMode(_) => "mode".into(),
        UiEvent::KeyState { key, .. } => format!("key:{key}"),
        UiEvent::EncoderState { pressed, .. } => format!("encoder:{}", pressed.is_some()),
        UiEvent::DisplayLines(_) | UiEvent::DisplayBuffer(_) => "display".into(),
        UiEvent::Ports { .. } => "ports".into(),
        UiEvent::Actions(_) => "actions".into(),
        UiEvent::ToggleState { event_id, .. } => format!("toggle:{event_id}"),
        UiEvent::OperationResult { operation, .. } => format!("operation:{operation}"),
        UiEvent::SplashSaved(_) => "splash-config".into(),
        UiEvent::SplashBufferSaved(_) => "splash-buffer".into(),
        UiEvent::ActionCleared(event_id) => format!("cleared:{event_id}"),
    })
}

impl UiEventReceiver {
    pub fn try_iter(&self) -> impl Iterator<Item = UiEvent> + '_ {
        std::iter::from_fn(|| {
            let mut queue = self.0.lock().ok()?;
            if queue.skipped > 0 {
                let skipped = std::mem::take(&mut queue.skipped);
                return Some(UiEvent::Log(format!(
                    "UI backlog compacted: {skipped} older updates omitted; latest state retained"
                )));
            }
            queue.events.pop_front()
        })
    }
}

impl Drop for UiEventReceiver {
    fn drop(&mut self) {
        if let Ok(mut queue) = self.0.lock() {
            queue.closed = true;
            queue.events.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_ui_has_bounded_backlog_and_receives_latest_states() {
        let (sender, receiver) = channel();
        for index in 0..5000 {
            sender
                .send(UiEvent::KeyState {
                    key: 2,
                    pressed: true,
                })
                .unwrap();
            sender.send(UiEvent::Log(format!("log {index}"))).unwrap();
        }
        sender
            .send(UiEvent::KeyState {
                key: 2,
                pressed: false,
            })
            .unwrap();
        assert!(sender.0.lock().unwrap().events.len() <= 1024);
        assert!(matches!(
            receiver.try_iter().last(),
            Some(UiEvent::KeyState {
                key: 2,
                pressed: false
            })
        ));
        drop(receiver);
        assert!(sender.send(UiEvent::Log("closed".into())).is_err());
    }

    #[test]
    fn taking_a_batch_does_not_discard_remaining_notifications() {
        let (sender, receiver) = channel();
        for _ in 0..300 {
            sender.send(UiEvent::Log("log".into())).unwrap();
        }
        assert_eq!(receiver.try_iter().take(256).count(), 256);
        assert_eq!(receiver.try_iter().count(), 44);
    }
}
