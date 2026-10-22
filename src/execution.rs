use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::actions::{ActionRunner, Instruction, NativeKeyboard};

#[derive(Clone)]
pub struct Cancellation {
    current: Arc<AtomicU64>,
    generation: u64,
}

impl Cancellation {
    pub fn new() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(0)),
            generation: 0,
        }
    }
    pub fn next(&self) -> Self {
        Self {
            current: self.current.clone(),
            generation: self.current.fetch_add(1, Ordering::SeqCst).wrapping_add(1),
        }
    }
    pub fn check(&self) -> Result<(), String> {
        if self.current.load(Ordering::SeqCst) == self.generation {
            Ok(())
        } else {
            Err("Action cancelled".into())
        }
    }
    pub fn wait(&self, duration: Duration) -> Result<(), String> {
        let start = Instant::now();
        loop {
            self.check()?;
            let remaining = duration.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Ok(());
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
}

pub enum WorkerEvent {
    Display(Vec<String>),
    Completed(Result<(), String>),
}

pub struct Work {
    pub instructions: Vec<Instruction>,
    pub steps: u64,
    pub cancellation: Cancellation,
    pub notify: Box<dyn FnMut(WorkerEvent) + Send>,
}

pub struct ActionWorker {
    sender: Option<SyncSender<Work>>,
    thread: Option<JoinHandle<()>>,
    cancellation: Cancellation,
}

impl ActionWorker {
    pub fn start() -> Result<Self, String> {
        let (sender, receiver) = mpsc::sync_channel::<Work>(1);
        let cancellation = Cancellation::new();
        let thread = thread::Builder::new()
            .name("keycorusted-actions".into())
            .spawn(move || {
                let mut keyboard = NativeKeyboard::default();
                while let Ok(mut work) = receiver.recv() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        for _ in 0..work.steps {
                            ActionRunner::execute(
                                &work.instructions,
                                &mut keyboard,
                                &work.cancellation,
                                &mut |lines| (work.notify)(WorkerEvent::Display(lines)),
                            )?;
                        }
                        Ok(())
                    }))
                    .unwrap_or_else(|_| {
                        keyboard = NativeKeyboard::default();
                        Err("Action worker panicked".into())
                    });
                    if result.is_err() {
                        keyboard = NativeKeyboard::default();
                    }
                    (work.notify)(WorkerEvent::Completed(result));
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
            cancellation,
        })
    }

    pub fn token(&self) -> Cancellation {
        self.cancellation.clone()
    }
    pub fn cancel(&mut self) {
        self.cancellation = self.cancellation.next();
    }
    pub fn submit(&self, work: Work) -> Result<(), String> {
        self.sender
            .as_ref()
            .ok_or("Action worker stopped")?
            .try_send(work)
            .map_err(|error| format!("Action worker unavailable: {error}"))
    }
}

impl Drop for ActionWorker {
    fn drop(&mut self) {
        self.cancel();
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_cancels_long_macro_and_joins_worker() {
        let worker = ActionWorker::start().unwrap();
        let (sender, receiver) = mpsc::channel();
        worker
            .submit(Work {
                instructions: vec![Instruction::Wait(Duration::from_secs(86_400))],
                steps: 1,
                cancellation: worker.token(),
                notify: Box::new(move |event| {
                    if let WorkerEvent::Completed(result) = event {
                        let _ = sender.send(result);
                    }
                }),
            })
            .unwrap();
        let start = Instant::now();
        drop(worker);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(
            receiver
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .is_err()
        );
    }
}
