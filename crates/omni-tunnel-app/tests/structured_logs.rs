use omni_tunnel_app::{AppController, AppEvent, LogLevel, LogRecord};

fn take_log(controller: &mut AppController, message: &str) -> LogRecord {
    loop {
        match controller.try_recv_event() {
            Some(AppEvent::Log(record)) if record.message == message => return record,
            Some(_) => continue,
            None => panic!("expected log record {message:?}"),
        }
    }
}

#[test]
fn structured_events_and_runtime_level_filter() {
    let mut controller = AppController::new().unwrap();
    while controller.try_recv_event().is_some() {}

    tracing::debug!(target: "omni_tunnel_app", answer = 42, "structured event");
    let record = take_log(&mut controller, "structured event");
    assert_eq!(record.level, LogLevel::Debug);
    assert_eq!(record.target, "omni_tunnel_app");
    assert_eq!(record.fields, vec![("answer".to_owned(), "42".to_owned())]);

    controller.set_log_level(LogLevel::Error).unwrap();
    tracing::info!(target: "omni_tunnel_app", "filtered by runtime level");
    while controller.try_recv_event().is_some() {}

    controller.set_log_level(LogLevel::Trace).unwrap();
    let span = tracing::info_span!(target: "omni_tunnel_app", "demo_span", port = 8080);
    let _entered = span.enter();
    tracing::trace!(target: "omni_tunnel_app", key = "value", "trace inside span");
    drop(_entered);

    let record = take_log(&mut controller, "trace inside span");
    assert_eq!(record.level, LogLevel::Trace);
    assert_eq!(record.spans, vec!["demo_span{port=8080}".to_owned()]);
    assert_eq!(record.fields, vec![("key".to_owned(), "value".to_owned())]);
}
