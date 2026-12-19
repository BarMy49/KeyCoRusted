use super::*;
use std::{
    fs, io,
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Wire {
    input: VecDeque<u8>,
    output: Vec<u8>,
    fail_read: bool,
    fail_write: bool,
    partial_write: bool,
}

struct FakeSerial(Arc<Mutex<Wire>>);

impl Read for FakeSerial {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut wire = self.0.lock().unwrap();
        if wire.fail_read {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if wire.input.is_empty() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = buffer.len().min(wire.input.len()).min(37);
        for byte in &mut buffer[..count] {
            *byte = wire.input.pop_front().unwrap();
        }
        Ok(count)
    }
}

impl Write for FakeSerial {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut wire = self.0.lock().unwrap();
        if wire.fail_write {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = if wire.partial_write {
            buffer.len().min(3)
        } else {
            buffer.len()
        };
        wire.output.extend_from_slice(&buffer[..count]);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        panic!("Serial flush is unbounded by Windows write timeouts")
    }
}

struct Rig {
    actor: EngineActor,
    events: crate::events::UiEventReceiver,
    wire: Arc<Mutex<Wire>>,
    directory: PathBuf,
}

impl Rig {
    fn new() -> Self {
        let directory = crate::storage::test_directory("engine-faults");
        let (sender, receiver) = mpsc::channel();
        let (events, event_receiver) = crate::events::channel();
        let mut actor = EngineActor::new(
            receiver,
            sender,
            events,
            directory.clone(),
            directory.join("actions.json"),
            None,
        );
        let wire = Arc::new(Mutex::new(Wire::default()));
        actor.port = Some(Box::new(FakeSerial(wire.clone())));
        actor.port_name = Some("TEST".into());
        actor.next_ping = Instant::now() + Duration::from_secs(86_400);
        Self {
            actor,
            events: event_receiver,
            wire,
            directory,
        }
    }

    fn commands(&self) -> Vec<Value> {
        let wire = self.wire.lock().unwrap();
        wire.output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    fn ready(&mut self) {
        self.actor.handle_message(json!({"type":"pong"}));
        self.actor.next_splash = None;
    }

    fn pump(&mut self) {
        for _ in 0..256 {
            let Ok(command) = self.actor.receiver.try_recv() else {
                break;
            };
            self.actor.handle_command(command);
        }
        self.actor.start_next_action();
    }

    fn finish(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.actor.active_action.is_some() || !self.actor.actions.is_empty() {
            self.pump();
            assert!(
                Instant::now() < deadline,
                "Action pipeline failed to finish"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.actor.cancel_actions();
        self.actor.worker.take();
        fs::remove_dir_all(&self.directory).unwrap();
    }
}

fn display_macro(script: &str) -> Action {
    Action {
        kind: crate::actions::ACTION_MACRO.into(),
        value: script.into(),
        ..Action::default()
    }
}

#[test]
fn late_connection_works_with_pong_and_without_boot_metadata() {
    let mut rig = Rig::new();
    assert!(rig.actor.send_json(&protocol::build_ping()));
    assert!(
        !rig.actor
            .send_json(&protocol::build_display_text(&["before".into()], true))
    );
    rig.ready();
    assert!(rig.actor.device_info.is_none());
    rig.actor.send_text(vec!["after".into()]);
    assert_eq!(
        rig.commands(),
        vec![
            protocol::build_ping(),
            protocol::build_display_text(&["after".into()], true)
        ]
    );
}

#[test]
fn logs_invalid_events_and_wrong_firmware_do_not_mark_device_responsive() {
    let mut rig = Rig::new();
    for bytes in [
        b"ordinary log\n".as_slice(),
        b"{\"type\":\"key\",\"key\":99,\"event\":\"down\"}\n",
        b"{\"type\":\"hello\",\"device\":\"other\",\"protocol\":9}\n",
    ] {
        rig.wire.lock().unwrap().input.extend(bytes);
        while !rig.wire.lock().unwrap().input.is_empty() {
            rig.actor.poll_serial();
        }
    }
    assert!(!rig.actor.device_responding);
    assert!(
        !rig.events
            .try_iter()
            .any(|event| matches!(event, UiEvent::KeyState { pressed: true, .. }))
    );
}

#[test]
fn partial_writes_are_completed_and_broken_writes_clean_up_connection() {
    let mut rig = Rig::new();
    rig.wire.lock().unwrap().partial_write = true;
    assert!(rig.actor.send_json(&protocol::build_ping()));
    assert_eq!(rig.commands(), vec![protocol::build_ping()]);
    rig.actor.serial_buffer.feed(b"{\"type\":");
    rig.wire.lock().unwrap().fail_write = true;
    assert!(!rig.actor.send_json(&protocol::build_ping()));
    assert!(rig.actor.port.is_none());
    assert!(rig.actor.serial_buffer.feed(b"\"pong\"}\n")[0]["type"] == "log");
    assert!(!rig.actor.device_responding);
    assert!(rig.events.try_iter().any(|event| matches!(
        event,
        UiEvent::Status {
            connected: false,
            ..
        }
    )));
}

#[test]
fn disconnect_sends_existing_command_without_an_unbounded_flush() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor.disconnect(true);
    assert_eq!(rig.commands(), vec![json!({"type":"disconnect"})]);
    assert!(rig.actor.port.is_none());
}

#[test]
fn broken_reads_cancel_active_and_queued_macros() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor
        .enqueue_action(None, display_macro("sleep: 60s\ndisplay: stale"), 1);
    rig.actor
        .enqueue_action(None, display_macro("display: queued"), 1);
    assert_eq!(rig.actor.actions.len(), 1);
    rig.wire.lock().unwrap().fail_read = true;
    rig.actor.poll_serial();
    assert!(rig.actor.active_action.is_none());
    assert!(rig.actor.actions.is_empty());
    assert!(rig.actor.port.is_none());
    rig.actor.worker.take();
    rig.pump();
    assert!(
        !rig.events
            .try_iter()
            .any(|event| matches!(event, UiEvent::DisplayLines(_)))
    );
}

#[test]
fn display_backpressure_sends_only_latest_update_after_acknowledgement() {
    let mut rig = Rig::new();
    rig.ready();
    for text in ["first", "second", "latest"] {
        rig.actor.send_text(vec![text.into()]);
    }
    assert_eq!(rig.commands().len(), 1);
    rig.actor
        .handle_message(json!({"type":"ack","command":"display","result":{"mode":"text"}}));
    rig.actor.tick_timers();
    assert_eq!(rig.commands().len(), 2);
    assert_eq!(rig.commands()[1]["lines"][0], "latest");
    rig.actor.display_deadline = Some(Instant::now() - Duration::from_secs(1));
    rig.actor.tick_timers();
    assert!(!rig.actor.display_pending);
}

#[test]
fn game_transition_cancels_jobs_blocks_commands_and_discards_stale_results() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor
        .enqueue_action(None, display_macro("sleep: 60s\ndisplay: stale"), 1);
    let sequence = rig.actor.active_action.as_ref().unwrap().0;
    rig.actor
        .handle_message(json!({"type":"mode","state":"secret"}));
    assert!(!rig.actor.send_json(&protocol::build_ping()));
    rig.actor
        .handle_command(EngineCommand::ActionDisplay(sequence, vec!["stale".into()]));
    rig.actor
        .handle_message(json!({"type":"mode","state":"normal"}));
    assert!(rig.actor.send_json(&protocol::build_ping()));
    assert_eq!(rig.commands(), vec![protocol::build_ping()]);
    assert!(
        !rig.events
            .try_iter()
            .any(|event| matches!(event, UiEvent::DisplayLines(_)))
    );
}

#[test]
fn macros_are_fifo_and_overload_is_bounded_and_visible() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor.enqueue_action(
        None,
        display_macro("display: ONE\nsleep: 10\ndisplay: TWO"),
        1,
    );
    rig.actor
        .enqueue_action(None, display_macro("display: THREE"), 1);
    rig.finish();
    let lines = rig
        .events
        .try_iter()
        .filter_map(|event| match event {
            UiEvent::DisplayLines(lines) => Some(lines.join(" ")),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(lines, ["ONE", "TWO", "THREE"]);
    rig.actor
        .enqueue_action(None, display_macro("sleep: 60s"), 1);
    for _ in 0..300 {
        rig.actor
            .enqueue_action(None, display_macro("display: queued"), 1);
    }
    assert_eq!(rig.actor.actions.len(), 256);
    assert_eq!(
        rig.events
            .try_iter()
            .filter(
                |event| matches!(event, UiEvent::Log(message) if message.contains("queue full"))
            )
            .count(),
        44
    );
}

#[test]
fn stale_system_status_cannot_replace_newer_display_request() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor.display_sequence = 20;
    rig.actor.status_in_flight = true;
    rig.actor.handle_command(EngineCommand::SystemStatusReady(
        19,
        vec!["STALE".into()],
        None,
    ));
    assert!(!rig.actor.status_in_flight);
    assert!(
        !rig.events
            .try_iter()
            .any(|event| matches!(event, UiEvent::DisplayLines(_)))
    );
}

#[test]
fn failed_action_save_reports_failure_and_keeps_previous_state() {
    let mut rig = Rig::new();
    fs::write(&rig.actor.store.path, b"damaged").unwrap();
    rig.actor.handle_command(EngineCommand::SetAction(
        "key:2:down".into(),
        display_macro("display: TEST"),
    ));
    assert!(rig.actor.store.actions.is_empty());
    assert_eq!(fs::read(&rig.actor.store.path).unwrap(), b"damaged");
    assert!(
        rig.events
            .try_iter()
            .any(|event| matches!(event, UiEvent::OperationResult { result: Err(_), .. }))
    );
}

#[test]
fn rapid_key_one_taps_are_preserved_before_the_release_grace_expires() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor
        .store
        .actions
        .insert("key:1:down".into(), display_macro("display: TAP"));
    for _ in 0..3 {
        rig.actor
            .handle_message(json!({"type":"key","key":1,"event":"down"}));
        rig.actor
            .handle_message(json!({"type":"key","key":1,"event":"up"}));
    }
    let ready = Some(Instant::now() - Duration::from_secs(1));
    for pending in &mut rig.actor.completed_key_one_taps {
        pending.dispatch_at = ready;
    }
    rig.actor.pending_key_one_tap.as_mut().unwrap().dispatch_at = ready;
    rig.actor.flush_key_one_tap();
    rig.finish();
    assert_eq!(
        rig.events
            .try_iter()
            .filter(|event| matches!(event, UiEvent::DisplayLines(lines) if lines == &["TAP"]))
            .count(),
        3
    );
}

#[test]
fn known_incompatible_firmware_cannot_reenable_actions_with_a_pong() {
    let mut rig = Rig::new();
    rig.actor
        .handle_message(json!({"type":"hello","device":"other","protocol":9}));
    rig.actor.handle_message(json!({"type":"pong"}));
    rig.actor
        .handle_message(json!({"type":"key","key":2,"event":"down"}));
    assert!(!rig.actor.device_responding);
    assert!(
        !rig.events
            .try_iter()
            .any(|event| matches!(event, UiEvent::KeyState { pressed: true, .. }))
    );
}

#[test]
fn immediate_cancellation_does_not_drop_the_first_reconnected_action() {
    let mut rig = Rig::new();
    rig.ready();
    for _ in 0..50 {
        rig.actor
            .enqueue_action(None, display_macro("sleep: 60s"), 1);
        rig.actor.cancel_actions();
        rig.actor
            .enqueue_action(None, display_macro("display: RECOVERED"), 1);
        rig.finish();
    }
    assert_eq!(
        rig.events
            .try_iter()
            .filter(
                |event| matches!(event, UiEvent::DisplayLines(lines) if lines == &["RECOVERED"])
            )
            .count(),
        50
    );
}

#[test]
fn active_macro_wait_is_interrupted_before_following_instructions() {
    let mut rig = Rig::new();
    rig.ready();
    rig.actor.enqueue_action(
        None,
        display_macro("display: STARTED\nsleep: 60s\ndisplay: STALE"),
        1,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        rig.pump();
        if rig
            .events
            .try_iter()
            .any(|event| matches!(event, UiEvent::DisplayLines(lines) if lines == ["STARTED"]))
        {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(30));
    rig.actor.cancel_actions();
    rig.actor
        .enqueue_action(None, display_macro("display: RESUMED"), 1);
    rig.finish();
    let lines = rig
        .events
        .try_iter()
        .filter_map(|event| match event {
            UiEvent::DisplayLines(lines) => Some(lines.join(" ")),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(lines, ["RESUMED"]);
}

#[test]
#[ignore = "Two-hour simulated soak; KEYCORUSTED_SOAK_SECONDS overrides duration"]
fn simulated_reliability_soak() {
    let seconds = std::env::var("KEYCORUSTED_SOAK_SECONDS")
        .ok()
        .map(|value| value.parse::<u64>().expect("Invalid soak duration"))
        .unwrap_or(7200);
    let mut rig = Rig::new();
    rig.ready();
    let start = Instant::now();
    let mut cycles = 0u64;
    let mut next_report = Duration::ZERO;
    let completed = Arc::new(AtomicUsize::new(0));
    while start.elapsed() < Duration::from_secs(seconds) {
        for _ in 0..32 {
            rig.actor
                .enqueue_action(None, display_macro("display: SOAK"), 1);
        }
        rig.finish();
        let count = rig
            .events
            .try_iter()
            .filter(|event| matches!(event, UiEvent::DisplayLines(_)))
            .count();
        assert_eq!(count, 32);
        completed.fetch_add(count, Ordering::Relaxed);
        assert!(rig.actor.actions.is_empty());
        assert!(rig.actor.active_action.is_none());
        if cycles.is_multiple_of(10) {
            rig.actor
                .handle_message(json!({"type":"mode","state":"secret"}));
            assert!(!rig.actor.send_json(&protocol::build_ping()));
            rig.actor
                .handle_message(json!({"type":"mode","state":"normal"}));
            let _ = rig.events.try_iter().count();
        }
        if cycles.is_multiple_of(17) {
            rig.actor.serial_buffer.feed(&vec![b'x'; 5000]);
            let recovery = rig
                .actor
                .serial_buffer
                .feed(b"discarded\n{\"type\":\"pong\"}\n");
            assert_eq!(recovery, vec![json!({"type":"pong"})]);
        }
        if cycles.is_multiple_of(23) {
            rig.actor
                .connection_failed("Injected soak disconnect".into());
            rig.actor.port = Some(Box::new(FakeSerial(rig.wire.clone())));
            rig.actor.port_name = Some("TEST".into());
            rig.ready();
            let _ = rig.events.try_iter().count();
        }
        rig.actor
            .handle_message(json!({"type":"ack","command":"display","result":{"mode":"text"}}));
        rig.actor.next_ping = Instant::now() + Duration::from_secs(86_400);
        rig.actor.next_splash = None;
        rig.actor.tick_timers();
        let _ = rig.events.try_iter().count();
        rig.wire.lock().unwrap().output.clear();
        if cycles.is_multiple_of(37) {
            rig.actor
                .enqueue_action(None, display_macro("sleep: 60s"), 1);
            rig.actor.cancel_actions();
            rig.actor
                .enqueue_action(None, display_macro("display: RESUMED"), 1);
            rig.finish();
            assert_eq!(
                rig.events
                    .try_iter()
                    .filter(|event| matches!(event, UiEvent::DisplayLines(_)))
                    .count(),
                1
            );
        }
        cycles += 1;
        if start.elapsed() >= next_report {
            println!(
                "soak elapsed={}s cycles={cycles} completed_jobs={} pending=0 active=0",
                start.elapsed().as_secs(),
                completed.load(Ordering::Relaxed)
            );
            next_report += Duration::from_secs(60);
        }
    }
    println!(
        "soak PASS elapsed={}s cycles={cycles} completed_jobs={}",
        start.elapsed().as_secs(),
        completed.load(Ordering::Relaxed)
    );
}

#[test]
#[ignore = "Live Pico protocol soak; requires KEYCORUSTED_LIVE_PORT and no other app holding the port"]
fn live_protocol_soak() {
    let port =
        std::env::var("KEYCORUSTED_LIVE_PORT").expect("Set KEYCORUSTED_LIVE_PORT explicitly");
    let seconds = std::env::var("KEYCORUSTED_LIVE_SECONDS")
        .ok()
        .map(|value| value.parse::<u64>().expect("Invalid live duration"))
        .unwrap_or(3600);
    let mut rig = Rig::new();
    rig.actor.auto_reconnect = true;
    rig.actor.connect(Some(port));
    let start = Instant::now();
    let mut next_report = Duration::ZERO;
    let mut acknowledgements = 0;
    let mut responses = 0;
    let mut keys = std::collections::BTreeSet::new();
    let mut directions = std::collections::BTreeSet::new();
    let mut encoder_button = false;
    let mut saw_secret = false;
    let mut saw_normal = false;
    let mut sent_text = false;
    let mut sent_image = false;
    let mut healthy_samples = 0u64;
    let mut waiting_samples = 0u64;
    let mut diagnostics = 0u64;
    let mut updates = 0u64;
    let mut next_update = Duration::from_secs(2);
    while start.elapsed() < Duration::from_secs(seconds) {
        rig.actor.poll_serial();
        rig.pump();
        if rig.actor.device_responding && rig.actor.device_mode == DeviceMode::Normal {
            if !sent_text {
                rig.actor.send_text(vec![
                    "DESKTOP AUDIT".into(),
                    "PROTOCOL 1".into(),
                    "128x32 OLED".into(),
                    "KEY TEST READY".into(),
                ]);
                sent_text = true;
            } else if acknowledgements > 0 && !sent_image {
                rig.actor.send_buffer(
                    (0..512)
                        .map(|index| if index % 2 == 0 { 0x55 } else { 0xAA })
                        .collect(),
                );
                sent_image = true;
            } else if sent_image
                && acknowledgements >= 2
                && !rig.actor.display_pending
                && start.elapsed() >= next_update
            {
                if updates.is_multiple_of(2) {
                    rig.actor
                        .send_text(vec!["DESKTOP AUDIT".into(), format!("UPDATE {updates}")]);
                } else {
                    rig.actor.send_buffer(
                        (0..512)
                            .map(|index| {
                                if (index + updates as usize).is_multiple_of(2) {
                                    0x55
                                } else {
                                    0xAA
                                }
                            })
                            .collect(),
                    );
                }
                updates += 1;
                next_update = start.elapsed() + Duration::from_secs(1);
            }
        }
        rig.actor.tick_timers();
        if rig.actor.port.is_some() && rig.actor.device_responding {
            healthy_samples += 1;
        } else {
            waiting_samples += 1;
        }
        for event in rig.events.try_iter() {
            match event {
                UiEvent::Log(message) => {
                    if message.starts_with("ACK display:") {
                        acknowledgements += 1;
                    }
                    if message.contains("failed")
                        || message.contains("ERROR")
                        || message.contains("timed out")
                    {
                        diagnostics += 1;
                        println!("live diagnostic: {message}");
                    }
                }
                UiEvent::KeyState { key, pressed: true } => {
                    keys.insert(key);
                }
                UiEvent::EncoderState {
                    direction: Some(direction),
                    steps,
                    pressed,
                } => {
                    if steps != 0 {
                        directions.insert(direction);
                    }
                    encoder_button |= pressed == Some(true);
                }
                UiEvent::EncoderState {
                    pressed: Some(true),
                    ..
                } => encoder_button = true,
                UiEvent::DeviceMode(secret) => {
                    saw_secret |= secret;
                    saw_normal |= !secret && saw_secret;
                }
                _ => {}
            }
        }
        if rig.actor.last_rx.elapsed() < Duration::from_millis(40) {
            responses += 1;
        }
        if start.elapsed() >= next_report {
            println!(
                "live elapsed={}s connected={} responding={} mode={:?} display_acks={acknowledgements} keys={keys:?} directions={directions:?} encoder_button={encoder_button} game_roundtrip={}",
                start.elapsed().as_secs(),
                rig.actor.port.is_some(),
                rig.actor.device_responding,
                rig.actor.device_mode,
                saw_secret && saw_normal
            );
            next_report += Duration::from_secs(60);
        }
        thread::sleep(Duration::from_millis(20));
    }
    let responsive_at_end = rig.actor.port.is_some() && rig.actor.device_responding;
    rig.actor.disconnect(false);
    assert!(
        sent_text && sent_image && acknowledgements >= 2,
        "Pico must acknowledge text and image commands"
    );
    assert!(responses > 0, "No valid firmware responses observed");
    assert!(
        responsive_at_end,
        "Pico was not responsive at the end of the run"
    );
    assert_eq!(
        diagnostics, 0,
        "Live run encountered serial, firmware, or acknowledgement errors"
    );
    println!(
        "live availability: healthy_samples={healthy_samples} waiting_samples={waiting_samples}"
    );
    println!(
        "live protocol PASS elapsed={}s acks={acknowledgements}; physical coverage keys={keys:?}, directions={directions:?}, encoder_button={encoder_button}, game_roundtrip={}",
        start.elapsed().as_secs(),
        saw_secret && saw_normal
    );
}
