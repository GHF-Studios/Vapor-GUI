use super::*;
use crate::diagnostics::diagnostic_details;
use std::fs;

pub(super) fn discover_workspace_tasks(root: &Path) -> std::io::Result<Vec<String>> {
    let task_directory = root.join("tasks");
    let entries = match fs::read_dir(task_directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut tasks = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !entry.file_type().ok()?.is_file()
                || !path
                    .extension()
                    .is_some_and(|extension| extension == "vapor")
            {
                return None;
            }
            path.file_stem()?.to_str().map(str::to_owned)
        })
        .collect::<Vec<_>>();
    tasks.sort();
    Ok(tasks)
}

impl IdeApp {
    pub(super) fn start_vapor_task(&mut self, task: &str, preview: bool) {
        if self.workspace.pending.is_some() {
            self.workspace.status = "Wait for the current workspace action to finish.".to_owned();
            return;
        }
        if self.workspace.root.is_none() {
            self.workspace.status = "Open a repository before running its tasks.".to_owned();
            return;
        }
        if self.editor.documents.values().any(Document::is_dirty) {
            self.workspace.status =
                "Save or discard your edits before running a repository task.".to_owned();
            return;
        }
        self.interface.console.history.clear();
        self.interface.console.history.push(ConsoleRecord::new(
            console_timestamp(),
            ConsoleLevel::Input,
            "task",
            format!("{}task run {task}", if preview { "preview: " } else { "" }),
        ));
        self.send(
            ClientAction::Workspace(WorkspaceAction::RunTask {
                name: task.to_owned(),
                preview,
            }),
            PendingAction::Task(task.to_owned()),
        );
        self.interface
            .workbench
            .open_tool_window(ToolWindow::Console);
        self.workspace.status = if preview {
            format!("Previewing task '{task}'...")
        } else {
            format!("Running task '{task}'...")
        };
    }

    pub(super) fn cancel_vapor_task(&mut self) {
        let Some(pending) = self.workspace.pending.as_ref() else {
            return;
        };
        if !matches!(pending.action, PendingAction::Task(_)) {
            return;
        }
        let Some(operation_id) = pending.operation_id.clone() else {
            self.workspace.status = "The task is still being accepted by Vapor.".to_owned();
            return;
        };
        let Some(client) = self.service.client.as_mut() else {
            self.workspace.status = "The Vapor connection was lost.".to_owned();
            return;
        };
        match client.send(
            ClientAction::Session(vapor_client_protocol::SessionAction::CancelOperation {
                operation_id,
            }),
            None,
        ) {
            Ok(_) => self.workspace.status = "Stopping repository task...".to_owned(),
            Err(error) => self.workspace.status = format!("Could not stop task: {error}"),
        }
    }
}

fn console_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

fn diagnostic_severity_label(severity: vapor_gui_core::DiagnosticSeverity) -> &'static str {
    match severity {
        vapor_gui_core::DiagnosticSeverity::Error => "Error",
        vapor_gui_core::DiagnosticSeverity::Warning => "Warning",
        vapor_gui_core::DiagnosticSeverity::Information => "Info",
        vapor_gui_core::DiagnosticSeverity::Hint => "Hint",
    }
}

impl IdeApp {
    pub(super) fn draw_bottom(&mut self, ui: &mut egui::Ui) {
        let mut task_to_run = None;
        let diagnostic_count = self
            .semantic
            .problems
            .count_filtered(&self.semantic.problem_filter);
        let total_diagnostic_count = self.semantic.problems.count();
        let operation_rows = self
            .service
            .client
            .as_ref()
            .map_or_else(Vec::new, |client| {
                let snapshot = client.latest_snapshot();
                crate::workbench::visible_operation_rows(
                    &snapshot.active_operations,
                    &snapshot.operation_history,
                )
            });
        vapor_gui_core::theme::tool_window_header(
            ui,
            "Workspace tools",
            Some("Problems · Console · Tasks"),
        );
        ui.horizontal(|ui| {
            if ui
                .selectable_label(
                    self.interface.workbench.active_tool_window == ToolWindow::Problems,
                    if diagnostic_count == total_diagnostic_count {
                        format!("Problems ({diagnostic_count})")
                    } else {
                        format!("Problems ({diagnostic_count}/{total_diagnostic_count})")
                    },
                )
                .clicked()
            {
                self.interface
                    .workbench
                    .open_tool_window(ToolWindow::Problems);
            }
            if ui
                .selectable_label(
                    self.interface.workbench.active_tool_window == ToolWindow::Console,
                    "Console",
                )
                .clicked()
            {
                self.interface
                    .workbench
                    .open_tool_window(ToolWindow::Console);
            }
            if ui
                .selectable_label(
                    self.interface.workbench.active_tool_window == ToolWindow::Tasks,
                    "Tasks",
                )
                .clicked()
            {
                self.interface.workbench.open_tool_window(ToolWindow::Tasks);
            }
            ui.separator();
            ui.weak(&self.language_server.status);
        });
        ui.separator();
        if self.interface.workbench.active_tool_window == ToolWindow::Console {
            if self.interface.console.history.is_empty() {
                ui.weak("Managed commands and toolchain output appear here.");
            }
            let console_result = self.interface.console.show_with_navigation(ui, true);
            if let Some(target) = console_result.navigation {
                let path = self.workspace.root.as_deref().and_then(|root| {
                    workspace_diagnostic_path(root, &target.file, &self.workspace.files)
                });
                if let Some(path) = path {
                    self.navigate_to_workspace_location(
                        &path,
                        target.line.saturating_sub(1) as usize,
                        target.column.saturating_sub(1) as usize,
                    );
                } else {
                    self.workspace.status =
                        "This console location is not inside the open workspace.".to_owned();
                }
            }
            if let Some(command) = console_result.command {
                self.submit_console_command(&command);
            }
        } else if self.interface.workbench.active_tool_window == ToolWindow::Tasks {
            let task_names = self.workspace.root.as_deref().map(discover_workspace_tasks);
            ui.strong("Repository tasks");
            match task_names {
                Some(Ok(tasks)) if !tasks.is_empty() => {
                    for task in tasks {
                        ui.horizontal(|ui| {
                            ui.label(&task);
                            let can_start = self.workspace.pending.is_none();
                            let mut launch = None;
                            if ui
                                .add_enabled(can_start, egui::Button::new("Run"))
                                .clicked()
                            {
                                launch = Some(false);
                            }
                            if ui
                                .add_enabled(can_start, egui::Button::new("Preview"))
                                .clicked()
                            {
                                launch = Some(true);
                            }
                            if let Some(preview) = launch {
                                task_to_run = Some((task.clone(), preview));
                            }
                        });
                    }
                }
                Some(Ok(_)) | None => {
                    ui.weak("No repository tasks found in this workspace.");
                }
                Some(Err(error)) => {
                    ui.colored_label(
                        egui::Color32::YELLOW,
                        format!("Could not list tasks: {error}"),
                    );
                }
            }
            let active_task = self.workspace.pending.as_ref().and_then(|pending| {
                if let PendingAction::Task(task) = &pending.action {
                    Some(task.clone())
                } else {
                    None
                }
            });
            if let Some(task) = active_task {
                ui.horizontal(|ui| {
                    ui.weak(format!("Task '{task}' is running…"));
                    if ui.button("Stop").clicked() {
                        self.cancel_vapor_task();
                    }
                });
            }
            ui.separator();
            ui.strong("Vapor operations");
            if operation_rows.is_empty() {
                ui.weak("Managed IDE operations will appear here when you run them.");
            } else {
                let row_height = ui
                    .text_style_height(&egui::TextStyle::Body)
                    .max(ui.spacing().interact_size.y);
                egui::ScrollArea::vertical()
                    .id_salt("ide-operation-history")
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, operation_rows.len(), |ui, visible_rows| {
                        for operation in &operation_rows[visible_rows] {
                            egui::Frame::new()
                                .fill(ui.visuals().faint_bg_color)
                                .inner_margin(egui::Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.strong(crate::workbench::operation_title(
                                            &operation.action,
                                        ));
                                        ui.weak(crate::workbench::operation_status_label(
                                            &operation.status,
                                        ));
                                        ui.weak(crate::workbench::operation_phase_label(
                                            operation.phase,
                                        ));
                                        if let Some(progress) = operation.progress {
                                            ui.add(
                                                egui::ProgressBar::new(progress.clamp(0.0, 1.0))
                                                    .desired_width(120.0),
                                            );
                                        }
                                    });
                                    if let OperationStatus::Failed { message } = &operation.status {
                                        ui.colored_label(egui::Color32::LIGHT_RED, message);
                                    }
                                });
                        }
                    });
            }
            if let Some((task, dry_run)) = task_to_run {
                self.start_vapor_task(&task, dry_run);
            }
        } else {
            let domains = self.semantic.problems.filter_domains();
            egui::ScrollArea::horizontal()
                .id_salt("ide-problem-filters")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.semantic.problem_filter.query)
                                .hint_text("Filter problems")
                                .desired_width(180.0),
                        );
                        egui::ComboBox::from_id_salt(ui.id().with("problem-severity"))
                            .selected_text(
                                self.semantic
                                    .problem_filter
                                    .severity
                                    .map_or("All severities", diagnostic_severity_label),
                            )
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.semantic.problem_filter.severity,
                                    None,
                                    "All severities",
                                );
                                for severity in [
                                    vapor_gui_core::DiagnosticSeverity::Error,
                                    vapor_gui_core::DiagnosticSeverity::Warning,
                                    vapor_gui_core::DiagnosticSeverity::Information,
                                    vapor_gui_core::DiagnosticSeverity::Hint,
                                ] {
                                    ui.selectable_value(
                                        &mut self.semantic.problem_filter.severity,
                                        Some(severity),
                                        diagnostic_severity_label(severity),
                                    );
                                }
                            });
                        egui::ComboBox::from_id_salt(ui.id().with("problem-origin"))
                            .selected_text(
                                self.semantic
                                    .problem_filter
                                    .origin
                                    .map_or("All producers", diagnostic_origin_label),
                            )
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.semantic.problem_filter.origin,
                                    None,
                                    "All producers",
                                );
                                for origin in [
                                    vapor_gui_core::DiagnosticOrigin::RustAnalyzer,
                                    vapor_gui_core::DiagnosticOrigin::Cargo,
                                    vapor_gui_core::DiagnosticOrigin::Rustc,
                                    vapor_gui_core::DiagnosticOrigin::Rustdoc,
                                    vapor_gui_core::DiagnosticOrigin::Vapor,
                                ] {
                                    ui.selectable_value(
                                        &mut self.semantic.problem_filter.origin,
                                        Some(origin),
                                        diagnostic_origin_label(origin),
                                    );
                                }
                            });
                        egui::ComboBox::from_id_salt(ui.id().with("problem-domain"))
                            .selected_text(
                                self.semantic
                                    .problem_filter
                                    .domain
                                    .as_deref()
                                    .unwrap_or("All domains"),
                            )
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.semantic.problem_filter.domain,
                                    None,
                                    "All domains",
                                );
                                for domain in &domains {
                                    ui.selectable_value(
                                        &mut self.semantic.problem_filter.domain,
                                        Some(domain.clone()),
                                        domain,
                                    );
                                }
                            });
                        egui::ComboBox::from_id_salt(ui.id().with("problem-scope"))
                            .selected_text(
                                self.semantic
                                    .problem_filter
                                    .scope
                                    .map_or("All scopes", |scope| scope.label()),
                            )
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.semantic.problem_filter.scope,
                                    None,
                                    "All scopes",
                                );
                                for scope in [
                                    vapor_gui_core::DiagnosticScope::Unspecified,
                                    vapor_gui_core::DiagnosticScope::Workspace,
                                    vapor_gui_core::DiagnosticScope::Document,
                                    vapor_gui_core::DiagnosticScope::SemanticObject,
                                    vapor_gui_core::DiagnosticScope::Operation,
                                ] {
                                    ui.selectable_value(
                                        &mut self.semantic.problem_filter.scope,
                                        Some(scope),
                                        scope.label(),
                                    );
                                }
                            });
                        if ui.small_button("Clear filters").clicked() {
                            self.semantic.problem_filter = Default::default();
                        }
                    });
                });
            let mut selected_diagnostic = None;
            let mut quick_fix_request = None;
            let row_height = ui
                .text_style_height(&egui::TextStyle::Body)
                .max(ui.spacing().interact_size.y);
            egui::ScrollArea::vertical()
                .id_salt("ide-diagnostics")
                .auto_shrink([false, false])
                .show_rows(ui, row_height, diagnostic_count, |ui, visible_rows| {
                    for ProblemRowRef {
                        path,
                        action,
                        diagnostic,
                        linked_diagnostics,
                    } in self
                        .semantic
                        .problems
                        .rows_in_filtered_range(visible_rows, &self.semantic.problem_filter)
                    {
                        let marker = match diagnostic.severity {
                            vapor_gui_core::DiagnosticSeverity::Error => "Error",
                            vapor_gui_core::DiagnosticSeverity::Warning => "Warning",
                            vapor_gui_core::DiagnosticSeverity::Information => "Info",
                            vapor_gui_core::DiagnosticSeverity::Hint => "Hint",
                        };
                        let span = diagnostic.primary.as_ref();
                        let navigation_span = span.or_else(|| diagnostic.related.first());
                        let line = navigation_span.map_or(1, |span| span.start_line as usize);
                        let column = navigation_span.map_or(1, |span| span.start_column as usize);
                        let target_path = path.cloned().or_else(|| {
                            let root = self.workspace.root.as_deref()?;
                            let span = navigation_span?;
                            workspace_diagnostic_path(root, &span.file, &self.workspace.files)
                        });
                        let code = diagnostic
                            .code
                            .as_deref()
                            .map_or(String::new(), |code| format!(" [{code}]"));
                        let mut origins = Vec::with_capacity(linked_diagnostics.len() + 1);
                        for origin in std::iter::once(diagnostic.origin).chain(
                            linked_diagnostics
                                .iter()
                                .map(|diagnostic| diagnostic.origin),
                        ) {
                            let label = diagnostic_origin_label(origin);
                            if !origins.contains(&label) {
                                origins.push(label);
                            }
                        }
                        let origins = origins.join(" + ");
                        let action = action
                            .filter(|action| !action.is_empty())
                            .map_or_else(String::new, |action| format!(" · {action}"));
                        let location = match (path, navigation_span) {
                            (Some(path), Some(span)) => format!(
                                "{}:{}:{}",
                                path.display(),
                                span.start_line,
                                span.start_column
                            ),
                            (Some(path), None) => path.display().to_string(),
                            (None, Some(span)) => {
                                format!("{}:{}:{}", span.file, span.start_line, span.start_column)
                            }
                            (None, None) => "workspace".to_owned(),
                        };
                        let has_quick_fix = self.language_server.ready
                            && diagnostic.origin == vapor_gui_core::DiagnosticOrigin::RustAnalyzer
                            && path.is_some_and(|path| {
                                path.extension().is_some_and(|extension| extension == "rs")
                                    && self.editor.documents.contains_key(path)
                            });
                        ui.horizontal(|ui| {
                            let action_width = if has_quick_fix { 82.0 } else { 0.0 };
                            let label_width =
                                (ui.available_width() - action_width - ui.spacing().item_spacing.x)
                                    .max(1.0);
                            let response = ui.add_sized(
                                [label_width, row_height],
                                egui::Button::selectable(
                                    false,
                                    format!(
                                        "{marker} · {origins}{action}{code}  {location}  {}",
                                        diagnostic.message
                                    ),
                                )
                                .truncate(),
                            );
                            let response = response.on_hover_ui(|ui| {
                                ui.label(diagnostic_details(diagnostic));
                                for linked in linked_diagnostics {
                                    ui.separator();
                                    ui.strong(diagnostic_origin_label(linked.origin));
                                    ui.label(diagnostic_details(linked));
                                }
                            });
                            if response.clicked()
                                && let Some(path) = &target_path
                            {
                                selected_diagnostic = Some((path.clone(), line, column));
                            }
                            if has_quick_fix
                                && let Some(path) = path
                                && ui
                                    .add_sized(
                                        [action_width, row_height],
                                        egui::Button::new("Quick fix"),
                                    )
                                    .clicked()
                            {
                                quick_fix_request = Some((path.clone(), diagnostic.clone()));
                            }
                        });
                    }
                });
            if let Some((path, line, column)) = selected_diagnostic {
                self.navigate_to_workspace_location(
                    &path,
                    line.saturating_sub(1),
                    column.saturating_sub(1),
                );
            }
            if let Some((path, diagnostic)) = quick_fix_request {
                self.request_diagnostic_code_actions(&path, &diagnostic);
            }
            if diagnostic_count == 0 {
                ui.weak("Rust Analyzer and managed build problems appear here.");
            }
        }
    }

    pub(super) fn submit_console_command(&mut self, line: &str) {
        use vapor_client_domain::{
            ConsoleCommand, ConsoleCommandOutcome, ConsoleCommandScope, console_command_catalog,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or_default();
        self.interface.console.history.push(ConsoleRecord::new(
            now,
            ConsoleLevel::Input,
            "console",
            line,
        ));
        match ConsoleCommand::parse(line) {
            Ok(ConsoleCommand::Help) => {
                for command in console_command_catalog(ConsoleCommandScope::Workspace) {
                    self.interface.console.history.push(
                        ConsoleRecord::new(now, ConsoleLevel::Info, "help", command.path)
                            .field("description", command.summary),
                    );
                }
            }
            Ok(ConsoleCommand::Status) => self.interface.console.history.push(ConsoleRecord::new(
                now,
                ConsoleLevel::Info,
                "ide",
                self.workspace.status.clone(),
            )),
            Ok(command) => match command.outcome() {
                ConsoleCommandOutcome::Action(action) => {
                    if let Some(service) = self.service.client.as_mut() {
                        match service.send(*action, None) {
                            Ok(request_id) => {
                                self.interface.console_requests.insert(request_id.0);
                            }
                            Err(error) => self.interface.console.history.push(ConsoleRecord::new(
                                now,
                                ConsoleLevel::Error,
                                "vapor",
                                error.to_string(),
                            )),
                        }
                    } else {
                        self.interface.console.history.push(ConsoleRecord::new(
                            now,
                            ConsoleLevel::Error,
                            "vapor",
                            "Vapor service is disconnected",
                        ));
                    }
                }
                ConsoleCommandOutcome::Help | ConsoleCommandOutcome::Status => unreachable!(),
            },
            Err(error) => self.interface.console.history.push(ConsoleRecord::new(
                now,
                ConsoleLevel::Error,
                "console",
                format!("{error:?}"),
            )),
        }
    }
}
