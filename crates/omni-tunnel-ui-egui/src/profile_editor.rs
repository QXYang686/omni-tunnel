//! Graphical editor for a single profile.
//!
//! The editor mirrors the profile TOML schema as widgets. It never exposes a
//! raw text area; saving validates the document through the same path parser
//! used by the runtime.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use eframe::egui;
use omni_tunnel_app::{
    AgentSetting, ConnectionDocument, ProfileDocument, TaskDocument, load_profile_document,
};

pub(crate) enum EditorAction {
    None,
    Save,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AgentMode {
    Default,
    Disabled,
    Path,
}

struct AgentEditor {
    mode: AgentMode,
    path: String,
}

impl AgentEditor {
    fn from_connection(agent: Option<AgentSetting>) -> Self {
        match agent {
            None | Some(AgentSetting::Enabled(true)) => Self::with_mode(AgentMode::Default, ""),
            Some(AgentSetting::Enabled(false)) => Self::with_mode(AgentMode::Disabled, ""),
            Some(AgentSetting::Path(path)) => Self::with_mode(AgentMode::Path, path),
        }
    }

    fn from_task(agent: Option<AgentSetting>) -> Self {
        match agent {
            Some(AgentSetting::Enabled(true)) => Self::with_mode(AgentMode::Default, ""),
            None | Some(AgentSetting::Enabled(false)) => Self::with_mode(AgentMode::Disabled, ""),
            Some(AgentSetting::Path(path)) => Self::with_mode(AgentMode::Path, path),
        }
    }

    fn with_mode(mode: AgentMode, path: impl Into<String>) -> Self {
        Self {
            mode,
            path: path.into(),
        }
    }

    fn to_connection(&self) -> Result<Option<AgentSetting>> {
        match self.mode {
            AgentMode::Default => Ok(None),
            AgentMode::Disabled => Ok(Some(AgentSetting::Enabled(false))),
            AgentMode::Path => Ok(Some(AgentSetting::Path(self.path_value()?))),
        }
    }

    fn to_task(&self) -> Result<AgentSetting> {
        match self.mode {
            AgentMode::Default => Ok(AgentSetting::Enabled(true)),
            AgentMode::Disabled => Ok(AgentSetting::Enabled(false)),
            AgentMode::Path => Ok(AgentSetting::Path(self.path_value()?)),
        }
    }

    fn path_value(&self) -> Result<String> {
        let path = self.path.trim();
        if path.is_empty() {
            return Err(anyhow!("agent socket/pipe path must not be empty"));
        }
        Ok(path.to_owned())
    }

    fn show(&mut self, ui: &mut egui::Ui, default_label: &str) {
        ui.vertical(|ui| {
            egui::ComboBox::from_id_salt("agent_mode")
                .selected_text(match self.mode {
                    AgentMode::Default => default_label,
                    AgentMode::Disabled => "Disabled",
                    AgentMode::Path => "Socket/pipe path",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.mode, AgentMode::Default, default_label);
                    ui.selectable_value(&mut self.mode, AgentMode::Disabled, "Disabled");
                    ui.selectable_value(&mut self.mode, AgentMode::Path, "Socket/pipe path");
                });
            if self.mode == AgentMode::Path {
                ui.add(
                    egui::TextEdit::singleline(&mut self.path).hint_text("/path/to/ssh-agent.sock"),
                );
            }
        });
    }
}

enum TaskEditor {
    Exec {
        command: String,
    },
    Shell,
    Agent {
        identity_files: String,
        agent: AgentEditor,
    },
    Forward {
        local: String,
        remote: String,
    },
    Watchdog {
        interval: String,
        count: String,
    },
}

impl TaskEditor {
    fn from_document(task: TaskDocument) -> Self {
        match task {
            TaskDocument::Exec { command } => Self::Exec { command },
            TaskDocument::Shell => Self::Shell,
            TaskDocument::Agent {
                identity_file,
                agent,
            } => Self::Agent {
                identity_files: identity_file.join("\n"),
                agent: AgentEditor::from_task(agent),
            },
            TaskDocument::Forward { local, remote } => Self::Forward {
                local: local.join("\n"),
                remote: remote.join("\n"),
            },
            TaskDocument::Watchdog { interval, count } => Self::Watchdog {
                interval: interval.to_string(),
                count: count.to_string(),
            },
        }
    }

    fn to_document(&self) -> Result<TaskDocument> {
        match self {
            Self::Exec { command } => Ok(TaskDocument::Exec {
                command: command.clone(),
            }),
            Self::Shell => Ok(TaskDocument::Shell),
            Self::Agent {
                identity_files,
                agent,
            } => Ok(TaskDocument::Agent {
                identity_file: split_lines(identity_files),
                agent: Some(agent.to_task()?),
            }),
            Self::Forward { local, remote } => Ok(TaskDocument::Forward {
                local: split_lines(local),
                remote: split_lines(remote),
            }),
            Self::Watchdog { interval, count } => Ok(TaskDocument::Watchdog {
                interval: parse_or_default(interval, 5, "watchdog interval")?,
                count: parse_or_default(count, 3, "watchdog count")?,
            }),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Exec { .. } => "Exec",
            Self::Shell => "Shell",
            Self::Agent { .. } => "Agent",
            Self::Forward { .. } => "Forward",
            Self::Watchdog { .. } => "Watchdog",
        }
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        match self {
            Self::Exec { command } => {
                ui.label("Command");
                ui.add(
                    egui::TextEdit::singleline(command)
                        .desired_width(440.0)
                        .hint_text("echo profile ready"),
                );
            }
            Self::Shell => {
                ui.label("Runs an interactive shell over this connection.");
            }
            Self::Agent {
                identity_files,
                agent,
            } => {
                egui::Grid::new("agent_task_grid")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Identity files");
                        ui.add(
                            egui::TextEdit::multiline(identity_files)
                                .desired_rows(2)
                                .desired_width(360.0)
                                .hint_text("one path per line"),
                        );
                        ui.end_row();
                        ui.label("Agent");
                        agent.show(ui, "Enabled (platform default)");
                        ui.end_row();
                    });
            }
            Self::Forward { local, remote } => {
                ui.label("Local rules");
                ui.add(
                    egui::TextEdit::multiline(local)
                        .desired_rows(2)
                        .desired_width(440.0)
                        .hint_text("one per line, e.g. 9000:127.0.0.1:9001"),
                );
                ui.label("Remote rules");
                ui.add(
                    egui::TextEdit::multiline(remote)
                        .desired_rows(2)
                        .desired_width(440.0)
                        .hint_text("one per line, e.g. socks5://127.0.0.1:1081"),
                );
            }
            Self::Watchdog { interval, count } => {
                ui.horizontal(|ui| {
                    ui.label("Interval");
                    ui.add(egui::TextEdit::singleline(interval).desired_width(60.0));
                    ui.label("Count");
                    ui.add(egui::TextEdit::singleline(count).desired_width(60.0));
                });
            }
        }
    }
}

pub(crate) struct ProfileEditor {
    path: Option<PathBuf>,
    pub(crate) name: String,
    connection_enabled: bool,
    host: String,
    user: String,
    port: String,
    identity_files: String,
    password: String,
    jump: String,
    agent: AgentEditor,
    tasks: Vec<TaskEditor>,
    pub(crate) error: Option<String>,
}

impl ProfileEditor {
    pub(crate) fn open(path: &Path, name: &str) -> Result<Self> {
        let document = load_profile_document(path)?;
        Ok(Self::from_document(
            Some(path.to_path_buf()),
            name.to_owned(),
            document,
        ))
    }

    pub(crate) fn new() -> Self {
        Self::from_document(None, String::new(), default_document())
    }

    fn from_document(path: Option<PathBuf>, name: String, document: ProfileDocument) -> Self {
        let (connection_enabled, connection) = match document.connection {
            Some(connection) => (true, connection),
            None => (false, ConnectionDocument::default()),
        };
        Self {
            path,
            name,
            connection_enabled,
            host: connection.host.unwrap_or_default(),
            user: connection.user.unwrap_or_default(),
            port: connection
                .port
                .map(|port| port.to_string())
                .unwrap_or_default(),
            identity_files: connection.identity_file.join("\n"),
            password: connection.password.unwrap_or_default(),
            jump: connection.jump.unwrap_or_default(),
            agent: AgentEditor::from_connection(connection.agent),
            tasks: document
                .tasks
                .into_iter()
                .map(TaskEditor::from_document)
                .collect(),
            error: None,
        }
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub(crate) fn to_document(&self) -> Result<ProfileDocument> {
        let connection = if self.connection_enabled {
            let port = if self.port.trim().is_empty() {
                None
            } else {
                Some(
                    self.port
                        .trim()
                        .parse::<u16>()
                        .map_err(|_| anyhow!("invalid port '{}'", self.port.trim()))?,
                )
            };
            Some(ConnectionDocument {
                host: non_empty(&self.host),
                user: non_empty(&self.user),
                port,
                identity_file: split_lines(&self.identity_files),
                password: if self.password.is_empty() {
                    None
                } else {
                    Some(self.password.clone())
                },
                jump: non_empty(&self.jump),
                agent: self.agent.to_connection()?,
            })
        } else {
            None
        };
        let mut tasks = Vec::with_capacity(self.tasks.len());
        for task in &self.tasks {
            tasks.push(task.to_document()?);
        }
        Ok(ProfileDocument { connection, tasks })
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui) -> EditorAction {
        let mut action = EditorAction::None;
        let mut remove_task = None;

        if let Some(path) = &self.path {
            ui.label(format!("File: {}", path.display()));
        } else {
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.add(
                    egui::TextEdit::singleline(&mut self.name)
                        .desired_width(240.0)
                        .hint_text("work"),
                );
            });
        }
        ui.add_space(4.0);

        egui::ScrollArea::vertical()
            .max_height(540.0)
            .show(ui, |ui| {
                ui.checkbox(&mut self.connection_enabled, "Configure connection");
                if self.connection_enabled {
                    egui::Grid::new("connection_grid")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            text_row(ui, "Host", &mut self.host, "example.com");
                            text_row(ui, "User", &mut self.user, "alice");
                            text_row(ui, "Port", &mut self.port, "22");
                            ui.label("Identity files");
                            ui.add(
                                egui::TextEdit::multiline(&mut self.identity_files)
                                    .desired_rows(2)
                                    .desired_width(360.0)
                                    .hint_text("one path per line"),
                            );
                            ui.end_row();
                            ui.label("Password");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.password)
                                    .password(true)
                                    .desired_width(360.0)
                                    .hint_text("optional"),
                            );
                            ui.end_row();
                            text_row(
                                ui,
                                "Jump hosts",
                                &mut self.jump,
                                "alice@jump.example.com:22",
                            );
                            ui.label("Agent");
                            self.agent.show(ui, "Platform default");
                            ui.end_row();
                        });
                }

                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong("Tasks");
                    ui.menu_button("Add task", |ui| {
                        if ui.button("Exec").clicked() {
                            self.tasks.push(TaskEditor::Exec {
                                command: String::new(),
                            });
                            ui.close();
                        }
                        if ui.button("Shell").clicked() {
                            self.tasks.push(TaskEditor::Shell);
                            ui.close();
                        }
                        if ui.button("Agent").clicked() {
                            self.tasks.push(TaskEditor::Agent {
                                identity_files: String::new(),
                                agent: AgentEditor::with_mode(AgentMode::Default, ""),
                            });
                            ui.close();
                        }
                        if ui.button("Forward").clicked() {
                            self.tasks.push(TaskEditor::Forward {
                                local: String::new(),
                                remote: String::new(),
                            });
                            ui.close();
                        }
                        if ui.button("Watchdog").clicked() {
                            self.tasks.push(TaskEditor::Watchdog {
                                interval: "5".to_owned(),
                                count: "3".to_owned(),
                            });
                            ui.close();
                        }
                    });
                });

                for (index, task) in self.tasks.iter_mut().enumerate() {
                    ui.push_id(index, |ui| {
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(task.kind());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("Remove").clicked() {
                                            remove_task = Some(index);
                                        }
                                    },
                                );
                            });
                            task.show(ui);
                        });
                    });
                }
                if let Some(index) = remove_task {
                    self.tasks.remove(index);
                }
            });

        ui.separator();
        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::LIGHT_RED, error);
        }
        ui.horizontal(|ui| {
            if ui.button("Save profile").clicked() {
                action = EditorAction::Save;
            }
            if ui.button("Cancel").clicked() {
                action = EditorAction::Cancel;
            }
        });
        action
    }
}

fn default_document() -> ProfileDocument {
    ProfileDocument {
        connection: Some(ConnectionDocument {
            host: None,
            user: None,
            port: Some(22),
            identity_file: Vec::new(),
            password: None,
            jump: None,
            agent: None,
        }),
        tasks: vec![TaskDocument::Watchdog {
            interval: 5,
            count: 3,
        }],
    }
}

fn text_row(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(360.0)
            .hint_text(hint),
    );
    ui.end_row();
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn split_lines(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_or_default<T>(value: &str, default: T, label: &str) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let value = value.trim();
    if value.is_empty() {
        return Ok(default);
    }
    value
        .parse::<T>()
        .map_err(|err| anyhow!("invalid {label} '{value}': {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_round_trips_connection_and_tasks() {
        let document = ProfileDocument {
            connection: Some(ConnectionDocument {
                host: Some("example.com".to_owned()),
                user: Some("alice".to_owned()),
                port: Some(2200),
                identity_file: vec!["~/.ssh/id_ed25519".to_owned()],
                password: Some("secret".to_owned()),
                jump: Some("alice@jump.example.com".to_owned()),
                agent: Some(AgentSetting::Path("/tmp/agent.sock".to_owned())),
            }),
            tasks: vec![
                TaskDocument::Exec {
                    command: "echo ready".to_owned(),
                },
                TaskDocument::Agent {
                    identity_file: vec!["~/.ssh/id_ed25519".to_owned()],
                    agent: Some(AgentSetting::Enabled(true)),
                },
                TaskDocument::Forward {
                    local: vec!["9000:127.0.0.1:9001".to_owned()],
                    remote: vec!["socks5://127.0.0.1:1081".to_owned()],
                },
                TaskDocument::Watchdog {
                    interval: 5,
                    count: 3,
                },
            ],
        };

        let editor = ProfileEditor::from_document(None, "work".to_owned(), document.clone());
        let converted = editor.to_document().expect("editor should convert");

        assert_eq!(converted, document);
    }

    #[test]
    fn disabled_task_agent_is_written_explicitly() {
        let document = ProfileDocument {
            connection: None,
            tasks: vec![TaskDocument::Agent {
                identity_file: vec!["~/.ssh/id_ed25519".to_owned()],
                agent: None,
            }],
        };

        let editor = ProfileEditor::from_document(None, String::new(), document);
        let converted = editor.to_document().expect("editor should convert");

        assert!(matches!(
            converted.tasks[0],
            TaskDocument::Agent {
                agent: Some(AgentSetting::Enabled(false)),
                ..
            }
        ));
    }

    #[test]
    fn invalid_port_is_reported_before_saving() {
        let mut editor = ProfileEditor::new();
        editor.port = "not-a-port".to_owned();

        let error = editor.to_document().expect_err("invalid port should fail");

        assert!(format!("{error:#}").contains("invalid port"), "{error:#}");
    }
}
