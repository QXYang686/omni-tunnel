use eframe::egui;
use omni_tunnel_app::{LogLevel, LogRecord};

fn log_level_color(level: LogLevel) -> egui::Color32 {
    match level {
        LogLevel::Trace => egui::Color32::from_rgb(139, 148, 158),
        LogLevel::Debug => egui::Color32::from_rgb(88, 166, 255),
        LogLevel::Info => egui::Color32::from_rgb(63, 185, 80),
        LogLevel::Warn => egui::Color32::from_rgb(210, 153, 34),
        LogLevel::Error => egui::Color32::from_rgb(248, 81, 73),
    }
}

pub(crate) fn log_matches(record: &LogRecord, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    record.message.to_lowercase().contains(query)
        || record.target.to_lowercase().contains(query)
        || record
            .profile
            .as_deref()
            .is_some_and(|profile| profile.to_lowercase().contains(query))
        || record
            .spans
            .iter()
            .any(|span| span.to_lowercase().contains(query))
        || record.fields.iter().any(|(key, value)| {
            key.to_lowercase().contains(query) || value.to_lowercase().contains(query)
        })
}

pub(crate) fn render_log_row(ui: &mut egui::Ui, record: &LogRecord) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            egui::RichText::new(format!("+{:>7.3}s", record.elapsed.as_secs_f64()))
                .monospace()
                .weak(),
        );
        ui.label(
            egui::RichText::new(record.level.label())
                .monospace()
                .strong()
                .color(log_level_color(record.level)),
        );
        if let Some(profile) = &record.profile {
            ui.label(
                egui::RichText::new(format!("[{profile}]"))
                    .monospace()
                    .color(egui::Color32::from_rgb(42, 154, 162)),
            );
        }
        ui.label(egui::RichText::new(&record.target).monospace().weak());
        if !record.message.is_empty() {
            ui.label(&record.message);
        }
        for span in &record.spans {
            ui.label(egui::RichText::new(span).monospace().weak());
        }
        for (key, value) in &record.fields {
            ui.label(
                egui::RichText::new(format!("{key}={value}"))
                    .monospace()
                    .weak(),
            );
        }
    });
}

pub(crate) fn format_log_record(record: &LogRecord) -> String {
    let mut line = format!(
        "+{:.3}s {:<5} {}",
        record.elapsed.as_secs_f64(),
        record.level.label(),
        record.target
    );
    if let Some(profile) = &record.profile {
        line.push_str(&format!(" [{profile}]"));
    }
    if !record.message.is_empty() {
        line.push(' ');
        line.push_str(&record.message);
    }
    for span in &record.spans {
        line.push(' ');
        line.push_str(span);
    }
    for (key, value) in &record.fields {
        line.push_str(&format!(" {key}={value}"));
    }
    line
}
