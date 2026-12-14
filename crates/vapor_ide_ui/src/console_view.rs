use super::*;
use crate::diagnostics::diagnostic_details;
use std::{
    fs,
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc::{self, TryRecvError},
};

pub(super) struct TaskExecutionState {
    task: String,
    receiver: Receiver<TaskExecutionEvent>,
    cancel: mpsc::Sender<()>,
}

enum TaskExecutionEvent {
    Output(ConsoleLevel, String),
    Finished(TaskExecutionResult),
}

enum TaskExecutionResult {
    Completed,
    Cancelled,
    Failed(String),
}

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

fn vapor_cli_sibling_path(ide_executable: &Path) -> PathBuf {
    vapor_cli_sibling_path_for(ide_executable, cfg!(windows))
}

pub(super) fn vapor_cli_sibling_path_for(ide_executable: &Path, windows: bool) -> PathBuf {
    let mut filename: std::ffi::OsString = "vapor".into();
    if windows {
        filename.push(".exe");
    }
    ide_executable
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(filename)
}

pub(super) fn task_cli_arguments(
    task: &str,
    workspace: &Path,
    dry_run: bool,
) -> Vec<std::ffi::OsString> {
    let mut arguments = vec![
        "task".into(),
        "run".into(),
        task.into(),
        "--workspace".into(),
    ];
    arguments.push(workspace.as_os_str().to_owned());
    if dry_run {
        arguments.push("--dry-run".into());
    }
    arguments
}

impl IdeApp {
    pub(super) fn start_vapor_task(&mut self, task: &str, dry_run: bool) {
        if self.interface.task_execution.is_some() {
            self.workspace.status = "A repository task is already running.".to_owned();
            return;
        }
        let Some(workspace) = self.workspace.root.clone() else {
            self.workspace.status = "Open a repository before running its tasks.".to_owned();
            return;
        };
        let executable = match std::env::current_exe() {
            Ok(path) => vapor_cli_sibling_path(&path),
            Err(error) => {
                self.task_console_error(format!("Could not locate Vapor CLI: {error}"));
                return;
            }
        };
        if !executable.is_file() {
            self.task_console_error(format!(
                "Vapor CLI was not found beside this IDE: {}",
                executable.display()
            ));
            return;
        }

        let (sender, receiver) = mpsc::channel();
        let (cancel, cancel_receiver) = mpsc::channel();
        let task_name = task.to_owned();
        let arguments = task_cli_arguments(task, &workspace, dry_run);
        let worker_name = task_name.clone();
        let spawn = thread::Builder::new()
            .name("vapor-ide-repository-task".to_owned())
            .spawn(move || {
                let mut child = match Command::new(&executable)
                    .args(arguments)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                {
                    Ok(child) => child,
                    Err(error) => {
                        let _ = sender.send(TaskExecutionEvent::Finished(TaskExecutionResult::Failed(format!(
                            "Could not start {}: {error}",
                            executable.display()
                        ))));
                        return;
                    }
                };
                let stdout = child.stdout.take().expect("stdout was piped");
                let stderr = child.stderr.take().expect("stderr was piped");
                let stdout_sender = sender.clone();
                let stderr_sender = sender.clone();
                let stdout_reader = thread::spawn(move || {
                    forward_task_output(stdout, ConsoleLevel::Info, stdout_sender);
                });
                let stderr_reader = thread::spawn(move || {
                    forward_task_output(stderr, ConsoleLevel::Warn, stderr_sender);
                });
                let result = loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            break if status.success() {
                                TaskExecutionResult::Completed
                            } else {
                                TaskExecutionResult::Failed(format!(
                                    "Task '{worker_name}' exited with {status}."
                                ))
                            };
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break TaskExecutionResult::Failed(format!(
                                "Could not monitor task '{worker_name}': {error}"
                            ));
                        }
                    }
                    match cancel_receiver.try_recv() {
                        Ok(()) => {
                            let result = match child.kill() {
                                Ok(()) => match child.wait() {
                                    Ok(_) => TaskExecutionResult::Cancelled,
                                    Err(error) => TaskExecutionResult::Failed(format!(
                                        "Task '{worker_name}' was stopped but could not be reaped: {error}"
                                    )),
                                },
                                Err(error) => TaskExecutionResult::Failed(format!(
                                    "Could not stop task '{worker_name}': {error}"
                                )),
                            };
                            break result;
                        }
                        Err(TryRecvError::Disconnected) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break TaskExecutionResult::Failed(format!(
                                "Task '{worker_name}' lost its cancellation controller."
                            ));
                        }
                        Err(TryRecvError::Empty) => {}
                    }
                    thread::sleep(Duration::from_millis(100));
                };
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                let _ = sender.send(TaskExecutionEvent::Finished(result));
            });
        if let Err(error) = spawn {
            self.task_console_error(format!("Could not start repository task: {error}"));
            return;
        }
        let now = console_timestamp();
        self.interface.console.history.push(ConsoleRecord::new(
            now,
            ConsoleLevel::Input,
            "task",
            format!(
                "{}task run {task_name}",
                if dry_run { "preview: " } else { "" }
            ),
        ));
        self.interface.task_execution = Some(TaskExecutionState {
            task: task_name,
            receiver,
            cancel,
        });
        self.interface
            .workbench
            .open_tool_window(ToolWindow::Console);
        self.workspace.status = if dry_run {
            "Previewing repository task...".to_owned()
        } else {
            "Running repository task...".to_owned()
        };
    }

    pub(super) fn poll_task_execution(&mut self) {
        let Some(execution) = self.interface.task_execution.take() else {
            return;
        };
        let mut finished = false;
        loop {
            match execution.receiver.try_recv() {
                Ok(TaskExecutionEvent::Output(level, line)) => self
                    .interface
                    .console
                    .history
                    .push(ConsoleRecord::new(console_timestamp(), level, "task", line)),
                Ok(TaskExecutionEvent::Finished(TaskExecutionResult::Completed)) => {
                    self.interface.console.history.push(ConsoleRecord::new(
                        console_timestamp(),
                        ConsoleLevel::Success,
                        "task",
                        format!("Task '{}' completed.", execution.task),
                    ));
                    self.workspace.status = format!("Task '{}' completed.", execution.task);
                    finished = true;
                    break;
                }
                Ok(TaskExecutionEvent::Finished(TaskExecutionResult::Cancelled)) => {
                    self.interface.console.history.push(ConsoleRecord::new(
                        console_timestamp(),
                        ConsoleLevel::Warn,
                        "task",
                        format!("Task '{}' was stopped.", execution.task),
                    ));
                    self.workspace.status = format!("Task '{}' was stopped.", execution.task);
                    finished = true;
                    break;
                }
                Ok(TaskExecutionEvent::Finished(TaskExecutionResult::Failed(error))) => {
                    self.task_console_error(error);
                    finished = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.task_console_error(format!(
                        "Task '{}' stopped without reporting a result.",
                        execution.task
                    ));
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            self.interface.task_execution = Some(execution);
        }
    }

    fn task_console_error(&mut self, message: String) {
        self.workspace.status = message.clone();
        self.interface.console.history.push(ConsoleRecord::new(
            console_timestamp(),
            ConsoleLevel::Error,
            "task",
            message,
        ));
    }
}

fn forward_task_output(
    reader: impl std::io::Read,
    level: ConsoleLevel,
    sender: mpsc::Sender<TaskExecutionEvent>,
) {
    for line in BufReader::new(reader).lines() {
        match line {
            Ok(line) => {
                if sender
                    .send(TaskExecutionEvent::Output(level, line))
                    .is_err()
                {
                    return;
                }
            }
            Err(error) => {
                let _ = sender.send(TaskExecutionEvent::Output(
                    ConsoleLevel::Error,
                    format!("Could not read task output: {error}"),
                ));
                return;
            }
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
                            let can_start = self.interface.task_execution.is_none();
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
                            if let Some(dry_run) = launch {
                                task_to_run = Some((task.clone(), dry_run));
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
            if let Some(execution) = &self.interface.task_execution {
                let task = execution.task.clone();
                let cancel = execution.cancel.clone();
                ui.horizontal(|ui| {
                    ui.weak(format!("Task '{task}' is running…"));
                    if ui.button("Stop").clicked() {
                        let _ = cancel.send(());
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
