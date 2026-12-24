//! Approval modal rendering and decision routing for high-risk operations.
//!
//! This module converts agent approval requests (exec/apply-patch/MCP
//! elicitation) into a list-selection view with action-specific options and
//! shortcuts. It owns two important contracts:
//!
//! 1. Selection always emits an explicit decision event back to the app.
//! 2. MCP elicitation keeps `Esc` mapped to `Cancel`, even with custom
//!    keybindings, so dismissal never silently becomes "continue without info".
//!
//! This module does not evaluate whether an action is safe to run; it only
//! presents choices and routes user decisions.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::app::app_server_requests::ResolvedAppServerRequest;
#[cfg(test)]
use crate::app_command::AppCommand as Op;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::approval_ledger;
use crate::approval_ledger::Verdict;
use crate::bottom_pane::BottomPaneView;
use crate::bottom_pane::CancellationEvent;
use crate::bottom_pane::classifier_line::ClassifierLine;
use crate::bottom_pane::list_selection_view::ListSelectionView;
use crate::bottom_pane::list_selection_view::SelectionItem;
use crate::bottom_pane::list_selection_view::SelectionViewParams;
use crate::bottom_pane::popup_consts::accept_cancel_hint_line;
use crate::diff_model::FileChange;
use crate::exec_command::strip_bash_lc_and_escape;
use crate::history_cell;
use crate::history_cell::ReviewDecision;
use crate::key_hint;
use crate::key_hint::KeyBinding;
use crate::key_hint::KeyBindingListExt;
use crate::keymap::ApprovalKeymap;
use crate::keymap::ListAction;
use crate::keymap::ListKeymap;
use crate::render::highlight::highlight_bash_to_lines;
use crate::render::renderable::ColumnRenderable;
use crate::render::renderable::Renderable;
use crate::render::untrusted::escape_untrusted;
use codex_app_server_protocol::AdditionalPermissionProfile;
use codex_app_server_protocol::CommandExecutionApprovalDecision;
use codex_app_server_protocol::CommandExecutionApprovalKind;
use codex_app_server_protocol::FileChangeApprovalDecision;
use codex_app_server_protocol::FileSystemAccessMode;
use codex_app_server_protocol::FileSystemPath;
use codex_app_server_protocol::FileSystemSpecialPath;
use codex_app_server_protocol::McpServerElicitationAction;
use codex_app_server_protocol::NetworkApprovalContext;
use codex_app_server_protocol::NetworkApprovalProtocol;
use codex_app_server_protocol::NetworkPolicyRuleAction;
use codex_app_server_protocol::PermissionOrigins;
use codex_app_server_protocol::RequestId;
use codex_features::Features;
use codex_protocol::ThreadId;
use codex_protocol::approvals::RiskAssessment;
use codex_protocol::permission_display::PermissionDisplayInput;
use codex_protocol::permission_display::PermissionRowEmphasis;
use codex_protocol::permission_display::permission_display_rows;
use codex_protocol::request_permissions::PermissionGrantScope;
use codex_protocol::request_permissions::RequestPermissionProfile;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::LegacyAppPathString;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Wrap;

/// Request coming from the agent that needs user approval.
#[derive(Clone, Debug)]
pub(crate) enum ApprovalRequest {
    Exec(ExecApprovalRequest),
    Permissions(PermissionsApprovalRequest),
    ApplyPatch(ApplyPatchApprovalRequest),
    McpElicitation(McpElicitationApprovalRequest),
}

#[derive(Clone, Debug)]
pub(crate) struct ExecApprovalRequest {
    pub kind: CommandExecutionApprovalKind,
    pub thread_id: ThreadId,
    pub thread_label: Option<String>,
    pub id: String,
    pub environment_id: Option<String>,
    pub command: Vec<String>,
    pub reason: Option<String>,
    pub available_decisions: Vec<CommandExecutionApprovalDecision>,
    pub network_approval_context: Option<NetworkApprovalContext>,
    pub additional_permissions: Option<AdditionalPermissionProfile>,
    /// boa-codex: where each additional permission comes from, when the server says.
    pub permission_origins: Option<PermissionOrigins>,
    /// The directory the command runs in; what a remembered answer is tied to.
    pub cwd: Option<String>,
    /// boa-codex (classifier): the advisory verdict shown on one line right above the answers.
    /// `None` when the server sent no assessment, and then the prompt looks as it did before.
    pub risk: Option<RiskAssessment>,
}

#[derive(Clone, Debug)]
pub(crate) struct PermissionsApprovalRequest {
    pub thread_id: ThreadId,
    pub thread_label: Option<String>,
    pub call_id: String,
    pub environment_id: Option<String>,
    pub reason: Option<String>,
    pub permissions: RequestPermissionProfile,
    /// boa-codex: where each requested permission comes from, when the server says.
    pub permission_origins: Option<PermissionOrigins>,
}

#[derive(Clone, Debug)]
pub(crate) struct ApplyPatchApprovalRequest {
    pub thread_id: ThreadId,
    pub thread_label: Option<String>,
    pub id: String,
    pub reason: Option<String>,
    pub cwd: AbsolutePathBuf,
    pub changes: HashMap<PathBuf, FileChange>,
    /// boa-codex: a folder the patch needs write on besides the files it changes, which the
    /// prompt shows as a write of its own because approving the patch opens it.
    pub grant_root: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) struct McpElicitationApprovalRequest {
    pub thread_id: ThreadId,
    pub thread_label: Option<String>,
    pub server_name: String,
    pub environment_id: Option<String>,
    pub request_id: RequestId,
    pub message: String,
}

impl ApprovalRequest {
    pub(super) fn program_status_blocked_kind(
        &self,
    ) -> crate::terminal_program_status::ProgramStatusKind {
        use crate::terminal_program_status::ProgramStatusKind;
        match self {
            Self::Exec(_) | Self::Permissions(_) | Self::ApplyPatch(_) => {
                ProgramStatusKind::Permission
            }
            Self::McpElicitation(_) => ProgramStatusKind::Question,
        }
    }

    pub(super) fn thread_id(&self) -> ThreadId {
        match self {
            ApprovalRequest::Exec(request) => request.thread_id,
            ApprovalRequest::Permissions(request) => request.thread_id,
            ApprovalRequest::ApplyPatch(request) => request.thread_id,
            ApprovalRequest::McpElicitation(request) => request.thread_id,
        }
    }

    fn thread_label(&self) -> Option<&str> {
        match self {
            ApprovalRequest::Exec(request) => request.thread_label.as_deref(),
            ApprovalRequest::Permissions(request) => request.thread_label.as_deref(),
            ApprovalRequest::ApplyPatch(request) => request.thread_label.as_deref(),
            ApprovalRequest::McpElicitation(request) => request.thread_label.as_deref(),
        }
    }

    pub(super) fn matches_resolved_request(&self, request: &ResolvedAppServerRequest) -> bool {
        match (self, request) {
            (
                ApprovalRequest::Exec(request),
                ResolvedAppServerRequest::ExecApproval { thread_id, id },
            ) => request.thread_id.to_string() == *thread_id && request.id == *id,
            (
                ApprovalRequest::Permissions(request),
                ResolvedAppServerRequest::PermissionsApproval { thread_id, id },
            ) => request.thread_id.to_string() == *thread_id && request.call_id == *id,
            (
                ApprovalRequest::ApplyPatch(request),
                ResolvedAppServerRequest::FileChangeApproval { thread_id, id },
            ) => request.thread_id.to_string() == *thread_id && request.id == *id,
            (
                ApprovalRequest::McpElicitation(request),
                ResolvedAppServerRequest::McpElicitation {
                    server_name: resolved_server_name,
                    request_id: resolved_request_id,
                },
            ) => {
                request.server_name == *resolved_server_name
                    && request.request_id == *resolved_request_id
            }
            _ => false,
        }
    }
}

/// Modal overlay asking the user to approve or deny one or more requests.
pub(crate) struct ApprovalOverlay {
    current_request: Option<ApprovalRequest>,
    queue: Vec<ApprovalRequest>,
    app_event_tx: AppEventSender,
    list: ListSelectionView,
    options: Vec<ApprovalOption>,
    current_complete: bool,
    done: bool,
    features: Features,
    approval_keymap: ApprovalKeymap,
    list_keymap: ListKeymap,
}

impl ApprovalOverlay {
    pub fn new(
        request: ApprovalRequest,
        app_event_tx: AppEventSender,
        features: Features,
        approval_keymap: ApprovalKeymap,
        list_keymap: ListKeymap,
    ) -> Self {
        let mut view = Self {
            current_request: None,
            queue: Vec::new(),
            app_event_tx: app_event_tx.clone(),
            list: ListSelectionView::new(Default::default(), app_event_tx, list_keymap.clone()),
            options: Vec::new(),
            current_complete: false,
            done: false,
            features,
            approval_keymap,
            list_keymap,
        };
        view.set_current(request);
        view
    }

    pub fn enqueue_request(&mut self, req: ApprovalRequest) {
        self.queue.push(req);
    }

    fn dismiss_resolved_request(&mut self, request: &ResolvedAppServerRequest) -> bool {
        let queue_len = self.queue.len();
        self.queue
            .retain(|queued_request| !queued_request.matches_resolved_request(request));
        if self
            .current_request
            .as_ref()
            .is_some_and(|current_request| current_request.matches_resolved_request(request))
        {
            self.current_complete = true;
            self.advance_queue();
            return true;
        }

        self.queue.len() != queue_len
    }

    fn set_current(&mut self, request: ApprovalRequest) {
        self.current_complete = false;
        let header = build_header(&request);
        let (options, params) = Self::build_options(
            &request,
            header,
            &self.features,
            &self.approval_keymap,
            &self.list_keymap,
        );
        self.current_request = Some(request);
        self.options = options;
        self.list =
            ListSelectionView::new(params, self.app_event_tx.clone(), self.list_keymap.clone());
    }

    fn build_options(
        request: &ApprovalRequest,
        header: Box<dyn Renderable>,
        _features: &Features,
        approval_keymap: &ApprovalKeymap,
        list_keymap: &ListKeymap,
    ) -> (Vec<ApprovalOption>, SelectionViewParams) {
        let (options, title) = match request {
            ApprovalRequest::Exec(request) => {
                let title = if request.kind == CommandExecutionApprovalKind::WriteStdin {
                    request.command.get(2).map_or_else(
                        || "Would you like to send input to the existing terminal?".to_string(),
                        |process_id| {
                            format!("Would you like to send input to terminal {process_id}?")
                        },
                    )
                } else {
                    request.network_approval_context.as_ref().map_or_else(
                        || "Would you like to run the following command?".to_string(),
                        |network_approval_context| {
                            format!(
                                "Do you want to approve network access to \"{}\"?",
                                network_approval_context.host
                            )
                        },
                    )
                };
                (
                    exec_options_for(
                        &request.command,
                        &request.available_decisions,
                        request.network_approval_context.as_ref(),
                        request.additional_permissions.as_ref(),
                        approval_keymap,
                        request
                            .cwd
                            .as_deref()
                            .map(|cwd| (request.thread_id, cwd)),
                        /*split_into_tools*/
                        request.kind != CommandExecutionApprovalKind::WriteStdin,
                    ),
                    title,
                )
            }
            ApprovalRequest::Permissions(request) => (
                permissions_options(
                    approval_keymap,
                    request
                        .permissions
                        .file_system
                        .as_ref()
                        .and_then(codex_protocol::cwd_confinement::folder_grants)
                        .as_ref(),
                ),
                "Would you like to grant these permissions?".to_string(),
            ),
            ApprovalRequest::ApplyPatch(_) => (
                patch_options(approval_keymap),
                "Would you like to make the following edits?".to_string(),
            ),
            ApprovalRequest::McpElicitation(request) => (
                elicitation_options(approval_keymap),
                format!(
                    "{} needs your approval.",
                    crate::app_server_approval_conversions::mcp_server_label(
                        &request.server_name,
                        request.environment_id.as_deref()
                    )
                ),
            ),
        };

        let header = Box::new(ColumnRenderable::with([
            Paragraph::new(title.bold())
                .wrap(Wrap { trim: false })
                .into(),
            Line::from("").into(),
            header,
        ]));

        let items = options
            .iter()
            .map(|opt| {
                // boa-codex: the answer word in colour, so yes and no are told apart
                // at a glance: green for what runs the request, red for what refuses it.
                let (name_prefix_spans, name) = match opt.label.strip_prefix("Yes") {
                    Some(rest) => (vec!["Yes".green().bold()], rest.to_string()),
                    None => match opt.label.strip_prefix("No") {
                        Some(rest) => (vec!["No".red().bold()], rest.to_string()),
                        None => (Vec::new(), opt.label.clone()),
                    },
                };
                (opt, name_prefix_spans, name)
            })
            .map(|(opt, name_prefix_spans, name)| SelectionItem {
                name,
                name_prefix_spans,
                display_shortcut: approval_keymap.hint_for_bindings(&opt.shortcuts),
                dismiss_on_select: false,
                ..Default::default()
            })
            .collect();

        let params = SelectionViewParams {
            footer_hint: Some(approval_footer_hint(request, approval_keymap, list_keymap)),
            items,
            header,
            header_view_all_hint: approval_keymap
                .primary_hint("open_fullscreen", &approval_keymap.open_fullscreen),
            // boa-codex: no extra gap under the header, so the classifier line sits right
            // above the answers; the list keeps its own row for the "more above" mark.
            header_gap: 0,
            ..SelectionViewParams::picker()
        };

        (options, params)
    }

    fn apply_selection(&mut self, actual_idx: usize) {
        if self.current_complete {
            return;
        }
        let Some(option) = self.options.get(actual_idx) else {
            return;
        };
        if let Some(request) = self.current_request.as_ref() {
            match (request, &option.decision) {
                (ApprovalRequest::Exec(request), ApprovalDecision::Command(decision)) => {
                    self.handle_exec_decision(&request.id, &request.command, decision.clone());
                }
                (
                    ApprovalRequest::Exec(request),
                    ApprovalDecision::RememberCommand { decision, verdict },
                ) => {
                    if let Some(cwd) = request.cwd.as_deref() {
                        match verdict {
                            Verdict::Approved => {
                                for entry in approval_ledger::approved_entries(
                                    request.thread_id,
                                    &request.command,
                                    cwd,
                                    /*prefixes*/ None,
                                    wants_network(request.additional_permissions.as_ref()),
                                ) {
                                    approval_ledger::remember(entry);
                                }
                            }
                            Verdict::Rejected => {
                                approval_ledger::remember(approval_ledger::command_entry(
                                    request.thread_id,
                                    &request.command,
                                    cwd,
                                    *verdict,
                                    wants_network(request.additional_permissions.as_ref()),
                                ));
                            }
                        }
                    }
                    self.handle_exec_decision(&request.id, &request.command, decision.clone());
                }
                (ApprovalRequest::Exec(request), ApprovalDecision::RememberPrefixes { prefixes }) => {
                    if let Some(cwd) = request.cwd.as_deref() {
                        for entry in approval_ledger::approved_entries(
                            request.thread_id,
                            &request.command,
                            cwd,
                            Some(prefixes),
                            wants_network(request.additional_permissions.as_ref()),
                        ) {
                            approval_ledger::remember(entry);
                        }
                    }
                    self.handle_exec_decision(
                        &request.id,
                        &request.command,
                        CommandExecutionApprovalDecision::AcceptPrefixesForSession {
                            prefixes: prefixes.clone(),
                        },
                    );
                }
                (
                    ApprovalRequest::Permissions(request),
                    ApprovalDecision::Permissions(decision),
                ) => {
                    self.handle_permissions_decision(
                        &request.call_id,
                        &request.permissions,
                        *decision,
                    );
                }
                (ApprovalRequest::ApplyPatch(request), ApprovalDecision::FileChange(decision)) => {
                    self.handle_patch_decision(&request.id, decision.clone());
                }
                (
                    ApprovalRequest::McpElicitation(request),
                    ApprovalDecision::McpElicitation(decision),
                ) => {
                    self.handle_elicitation_decision(
                        &request.server_name,
                        &request.request_id,
                        *decision,
                    );
                }
                _ => {}
            }
        }

        self.current_complete = true;
        self.advance_queue();
    }

    fn handle_exec_decision(
        &self,
        id: &str,
        command: &[String],
        decision: CommandExecutionApprovalDecision,
    ) {
        let Some(request) = self.current_request.as_ref() else {
            return;
        };
        if request.thread_label().is_none() {
            let network_approval_context = match request {
                ApprovalRequest::Exec(request) => request.network_approval_context.as_ref(),
                ApprovalRequest::Permissions(_)
                | ApprovalRequest::ApplyPatch(_)
                | ApprovalRequest::McpElicitation(_) => None,
            };
            let subject = if let Some(network_approval_context) = network_approval_context {
                history_cell::ApprovalDecisionSubject::NetworkAccess {
                    target: network_approval_target(network_approval_context, command),
                }
            } else if let Some(target) = network_approval_command_target(command) {
                history_cell::ApprovalDecisionSubject::NetworkAccess {
                    target: target.to_string(),
                }
            } else {
                history_cell::ApprovalDecisionSubject::Command(command.to_vec())
            };
            let cell = history_cell::new_approval_decision_cell(
                subject,
                command_decision_to_review_decision(&decision),
                history_cell::ApprovalDecisionActor::User,
            );
            self.app_event_tx.send(AppEvent::InsertHistoryCell(cell));
        }
        let thread_id = request.thread_id();
        self.app_event_tx
            .exec_approval(thread_id, id.to_string(), decision);
    }

    fn handle_permissions_decision(
        &self,
        call_id: &str,
        permissions: &RequestPermissionProfile,
        decision: PermissionsDecision,
    ) {
        let Some(request) = self.current_request.as_ref() else {
            return;
        };
        let granted_permissions = match decision {
            PermissionsDecision::GrantForTurn
            | PermissionsDecision::GrantForTurnWithStrictAutoReview
            | PermissionsDecision::GrantForSession => permissions.clone(),
            // What the core accepts for this answer: the folders, and nothing else.
            PermissionsDecision::GrantFoldersForSession => RequestPermissionProfile {
                network: None,
                file_system: permissions
                    .file_system
                    .as_ref()
                    .and_then(codex_protocol::cwd_confinement::folder_grants),
            },
            PermissionsDecision::Deny => Default::default(),
        };
        let scope = if matches!(
            decision,
            PermissionsDecision::GrantForSession | PermissionsDecision::GrantFoldersForSession
        ) {
            PermissionGrantScope::Session
        } else {
            PermissionGrantScope::Turn
        };
        let strict_auto_review = matches!(
            decision,
            PermissionsDecision::GrantForTurnWithStrictAutoReview
        );
        if matches!(scope, PermissionGrantScope::Session) {
            for path in approval_ledger::path_grants(&granted_permissions) {
                approval_ledger::remember(approval_ledger::Entry {
                    thread_id: request.thread_id(),
                    subject: approval_ledger::Subject::Path(path),
                    verdict: Verdict::Approved,
                });
            }
        }
        if request.thread_label().is_none() {
            let message = if granted_permissions.is_empty() {
                "You did not grant additional permissions"
            } else if strict_auto_review {
                "You granted additional permissions with strict auto review"
            } else if matches!(scope, PermissionGrantScope::Session) {
                "You granted additional permissions for this session"
            } else {
                "You granted additional permissions"
            };
            self.app_event_tx.send(AppEvent::InsertHistoryCell(Box::new(
                crate::history_cell::PlainHistoryCell::new(vec![message.into()]),
            )));
        }
        let thread_id = request.thread_id();
        self.app_event_tx.request_permissions_response(
            thread_id,
            call_id.to_string(),
            codex_protocol::request_permissions::RequestPermissionsResponse {
                permissions: granted_permissions,
                scope,
                strict_auto_review,
            },
        );
    }

    fn handle_patch_decision(&self, id: &str, decision: FileChangeApprovalDecision) {
        let Some(thread_id) = self
            .current_request
            .as_ref()
            .map(ApprovalRequest::thread_id)
        else {
            return;
        };
        self.app_event_tx
            .patch_approval(thread_id, id.to_string(), decision);
    }

    fn handle_elicitation_decision(
        &self,
        server_name: &str,
        request_id: &RequestId,
        decision: McpServerElicitationAction,
    ) {
        let Some(thread_id) = self
            .current_request
            .as_ref()
            .map(ApprovalRequest::thread_id)
        else {
            return;
        };
        self.app_event_tx.resolve_elicitation(
            thread_id,
            server_name.to_string(),
            request_id.clone(),
            decision,
            /*content*/ None,
            /*meta*/ None,
        );
    }

    fn advance_queue(&mut self) {
        if let Some(next) = self.queue.pop() {
            self.set_current(next);
        } else {
            self.done = true;
        }
    }

    fn cancel_current_request(&mut self) {
        if self.done {
            return;
        }
        if !self.current_complete
            && let Some(request) = self.current_request.as_ref()
        {
            match request {
                ApprovalRequest::Exec(request) => {
                    self.handle_exec_decision(
                        &request.id,
                        &request.command,
                        CommandExecutionApprovalDecision::Cancel,
                    );
                }
                ApprovalRequest::Permissions(request) => {
                    self.handle_permissions_decision(
                        &request.call_id,
                        &request.permissions,
                        PermissionsDecision::Deny,
                    );
                }
                ApprovalRequest::ApplyPatch(request) => {
                    self.handle_patch_decision(&request.id, FileChangeApprovalDecision::Cancel);
                }
                ApprovalRequest::McpElicitation(request) => {
                    self.handle_elicitation_decision(
                        &request.server_name,
                        &request.request_id,
                        McpServerElicitationAction::Cancel,
                    );
                }
            }
        }
        self.queue.clear();
        self.done = true;
    }

    /// Apply approval-specific shortcuts before delegating to list navigation.
    ///
    /// `open_fullscreen` is handled here because it is orthogonal to list item
    /// selection and should work regardless of current highlighted row.
    fn try_handle_shortcut(&mut self, key_event: &KeyEvent) -> bool {
        if key_event.kind == KeyEventKind::Press
            && self.approval_keymap.open_fullscreen.is_pressed(*key_event)
            && let Some(request) = self.current_request.as_ref()
        {
            self.app_event_tx
                .send(AppEvent::FullScreenApprovalRequest(request.clone()));
            return true;
        }

        if key_event.kind == KeyEventKind::Press
            && self.approval_keymap.open_thread.is_pressed(*key_event)
            && let Some(request) = self.current_request.as_ref()
            && request.thread_label().is_some()
        {
            self.app_event_tx
                .send(AppEvent::SelectAgentThread(request.thread_id()));
            return true;
        }

        if self.list_keymap.cancel.is_pressed(*key_event) {
            self.cancel_current_request();
            return true;
        }

        if let Some(idx) = self
            .options
            .iter()
            .position(|opt| opt.shortcuts.iter().any(|s| s.is_press(*key_event)))
        {
            self.apply_selection(idx);
            true
        } else {
            false
        }
    }
}

impl BottomPaneView for ApprovalOverlay {
    fn keymap_contexts(&self) -> crate::keymap::KeymapContextSet {
        crate::keymap::KeymapContextSet::new(crate::keymap::KeymapContext::Approval)
            .with(crate::keymap::KeymapContext::List)
    }

    fn handle_key_event(&mut self, key_event: KeyEvent) {
        if self.try_handle_shortcut(&key_event) {
            return;
        }
        self.list.handle_key_event(key_event);
        if let Some(idx) = self.list.take_last_selected_index() {
            self.apply_selection(idx);
        }
    }

    fn on_ctrl_c(&mut self) -> CancellationEvent {
        self.cancel_current_request();
        CancellationEvent::Handled
    }

    fn is_complete(&self) -> bool {
        self.done
    }

    fn current_patch_approval(&self) -> Option<&ApplyPatchApprovalRequest> {
        let ApprovalRequest::ApplyPatch(patch) = self.current_request.as_ref()? else {
            return None;
        };
        Some(patch)
    }

    fn try_consume_approval_request(
        &mut self,
        request: ApprovalRequest,
    ) -> Option<ApprovalRequest> {
        self.enqueue_request(request);
        None
    }

    fn dismiss_app_server_request(&mut self, request: &ResolvedAppServerRequest) -> bool {
        self.dismiss_resolved_request(request)
    }

    fn terminal_title_requires_action(&self) -> bool {
        true
    }

    fn program_status_blocked_kind(
        &self,
    ) -> Option<crate::terminal_program_status::ProgramStatusKind> {
        self.current_request
            .as_ref()
            .map(ApprovalRequest::program_status_blocked_kind)
    }
}

impl Renderable for ApprovalOverlay {
    fn desired_height(&self, width: u16) -> u16 {
        self.list.desired_height(width)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        self.list.render(area, buf);
    }

    fn cursor_pos(&self, area: Rect) -> Option<(u16, u16)> {
        self.list.cursor_pos(area)
    }
}

fn approval_footer_hint(
    request: &ApprovalRequest,
    approval_keymap: &ApprovalKeymap,
    list_keymap: &ListKeymap,
) -> Line<'static> {
    let mut spans = accept_cancel_hint_line(
        list_keymap.primary_hint(ListAction::Accept),
        "to confirm",
        list_keymap.primary_hint(ListAction::Cancel),
        "to cancel",
    )
    .spans;
    if request.thread_label().is_some()
        && let Some(open_thread) =
            approval_keymap.primary_hint("open_thread", &approval_keymap.open_thread)
    {
        if !spans.is_empty() {
            spans.push(" or ".into());
        } else {
            spans.push("Press ".into());
        }
        spans.extend([open_thread.into(), " to open thread".into()]);
    }
    Line::from(spans)
}

fn network_approval_target(
    network_approval_context: &NetworkApprovalContext,
    command: &[String],
) -> String {
    if let Some(target) = network_approval_command_target(command) {
        return target.to_string();
    }

    let scheme = match network_approval_context.protocol {
        NetworkApprovalProtocol::Http => "http",
        NetworkApprovalProtocol::Https => "https",
        NetworkApprovalProtocol::Socks5Tcp => "socks5-tcp",
        NetworkApprovalProtocol::Socks5Udp => "socks5-udp",
    };
    format!("{scheme}://{}", network_approval_context.host)
}

fn network_approval_command_target(command: &[String]) -> Option<&str> {
    match command {
        [program, target] if program == "network-access" && !target.is_empty() => {
            Some(target.as_str())
        }
        [command] => command
            .strip_prefix("network-access ")
            .filter(|target| !target.is_empty()),
        _ => None,
    }
}

/// boa-codex: whether this request runs with the network, which is part of what a "don't ask
/// again" answer remembers.
fn wants_network(permissions: Option<&AdditionalPermissionProfile>) -> bool {
    permissions.is_some_and(|permissions| permissions.network.is_some())
}

/// boa-codex: one `New:` line per tool of `command` that is not approved yet, as program
/// and subcommands. The words an approval in this directory already has are dimmed,
/// wherever they stand, and the others are green: with `aws ec2` approved, `aws sts`
/// shows a dim `aws` and a green `sts`. Nothing for harmless words.
fn new_tool_lines(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
    network: bool,
) -> Vec<Line<'static>> {
    let Some(uses) = approval_ledger::tools_to_approve(thread_id, command, cwd, network) else {
        return new_exact_command_line(thread_id, command, cwd)
            .into_iter()
            .collect();
    };
    uses.iter()
        .filter(|tool_use| !tool_use.harmless)
        .filter_map(|tool_use| {
            // The program, its account and its subcommands: the deepest prefix without
            // another option.
            let shown = tool_use
                .ladder()
                .into_iter()
                .filter(|prefix| {
                    prefix
                        .iter()
                        .skip(tool_use.fixed_len)
                        .all(|word| !word.starts_with('-'))
                })
                .next_back()?;
            let known = approval_ledger::known_words(thread_id, cwd, &shown);
            if known.iter().all(|known| *known) {
                return None;
            }
            Some(new_line(&shown, &known))
        })
        .collect()
}

/// boa-codex: the same for a command that is remembered word for word (`ssh`, `rm`, ...):
/// the whole command line, word by word, compared with the approved command it shares
/// the most words with. With `ssh -o BatchMode=yes bastion-a 'uptime'` approved, the same
/// line for `bastion-b` shows only `bastion-b` in green and the rest dimmed. Nothing when
/// no approved command is for the same program (the command line below shows it all),
/// and nothing for a command of several lines.
fn new_exact_command_line(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
) -> Option<Line<'static>> {
    let text = strip_bash_lc_and_escape(command);
    if text.contains('\n') {
        return None;
    }
    let words: Vec<String> = text.split(' ').map(str::to_string).collect();
    let known = approval_ledger::known_words(thread_id, cwd, &words);
    // Nothing to compare with, or nothing that differs: the command line says it all.
    if known.iter().all(|known| *known) || !known.iter().any(|known| *known) {
        return None;
    }
    Some(new_line(&words, &known))
}

/// `New: ` and then `words`, the known ones dimmed and the new ones in green. Words of
/// the same kind that follow each other share a span.
fn new_line(words: &[String], known: &[bool]) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = vec!["New: ".into()];
    let mut start = 0;
    while start < words.len() {
        let is_known = known[start];
        let end = (start..words.len())
            .find(|index| known[*index] != is_known)
            .unwrap_or(words.len());
        // The words are compared as they are; only what is painted is escaped.
        let mut text = escape_untrusted(&words[start..end].join(" ")).into_owned();
        if end < words.len() {
            text.push(' ');
        }
        spans.push(if is_known {
            text.dim()
        } else {
            text.green().bold()
        });
        start = end;
    }
    Line::from(spans)
}

fn build_header(request: &ApprovalRequest) -> Box<dyn Renderable> {
    match request {
        ApprovalRequest::Exec(request) => {
            let mut header: Vec<Line<'static>> = Vec::new();
            if let Some(thread_label) = &request.thread_label {
                header.push(Line::from(vec![
                    "Thread: ".into(),
                    thread_label.clone().bold(),
                ]));
                header.push(Line::from(""));
            }
            if let Some(environment_id) = &request.environment_id {
                header.push(Line::from(vec![
                    "Environment: ".into(),
                    environment_id.clone().bold(),
                ]));
                header.push(Line::from(""));
            }
            if let Some(reason) = &request.reason {
                header.push(Line::from(vec![
                    "Reason: ".into(),
                    escape_untrusted(reason).into_owned().italic(),
                ]));
                header.push(Line::from(""));
            }
            // boa-codex: which tools the prompt is about, with the part an earlier
            // approval already shares dimmed and the part that is new in green.
            if request.kind != CommandExecutionApprovalKind::WriteStdin
                && request.network_approval_context.is_none()
                && let Some(cwd) = request.cwd.as_deref()
            {
                let lines = new_tool_lines(
                    request.thread_id,
                    &request.command,
                    cwd,
                    wants_network(request.additional_permissions.as_ref()),
                );
                if !lines.is_empty() {
                    header.extend(lines);
                    header.push(Line::from(""));
                }
            }
            if let Some(additional_permissions) = &request.additional_permissions {
                // boa-codex: one line per permission, what is new first.
                let block = additional_permissions_lines(
                    additional_permissions,
                    request.permission_origins.as_ref(),
                );
                if !block.is_empty() {
                    header.extend(block);
                    header.push(Line::from(""));
                }
            }
            if request.kind == CommandExecutionApprovalKind::WriteStdin {
                let input = request.command.last().map_or("", String::as_str);
                header.push(vec!["Input: ".into(), format!("{input:?}").into()].into());
            } else {
                // What runs, shown as it is written: a control character or a bidi
                // override in the command is printed as an escape, not painted away.
                let script = strip_bash_lc_and_escape(&request.command);
                let full_cmd = escape_untrusted(&script);
                let mut full_cmd_lines = highlight_bash_to_lines(&full_cmd);
                if let Some(first) = full_cmd_lines.first_mut() {
                    first.spans.insert(0, Span::from("$ "));
                }
                if request.network_approval_context.is_none() {
                    header.extend(full_cmd_lines);
                }
            }
            let command_block = Box::new(crate::terminal_hyperlinks::HyperlinkText::new(header));
            // boa-codex (classifier): the verdict, one row of its own right above the answers,
            // below everything else the prompt shows about this command, so it is read at the
            // moment of choosing. It is its own renderable rather than one more line of the
            // header so it is cut at the end in a narrow terminal instead of wrapped, and it
            // never pushes the answers off the screen. No assessment, no line: a prompt from
            // an older core looks exactly as it did.
            let header: Box<dyn Renderable> = match &request.risk {
                Some(risk) => ColumnRenderable::with(vec![
                    command_block as Box<dyn Renderable>,
                    Line::from("").into(),
                    Box::new(ClassifierLine::new(risk)) as Box<dyn Renderable>,
                ])
                .into(),
                None => command_block,
            };
            header
        }
        ApprovalRequest::Permissions(request) => {
            let mut header: Vec<Line<'static>> = Vec::new();
            if let Some(thread_label) = &request.thread_label {
                header.push(Line::from(vec![
                    "Thread: ".into(),
                    thread_label.clone().bold(),
                ]));
                header.push(Line::from(""));
            }
            if let Some(environment_id) = &request.environment_id {
                header.push(Line::from(vec![
                    "Environment: ".into(),
                    environment_id.clone().bold(),
                ]));
                header.push(Line::from(""));
            }
            if let Some(reason) = &request.reason {
                header.push(Line::from(vec![
                    "Reason: ".into(),
                    escape_untrusted(reason).into_owned().italic(),
                ]));
                header.push(Line::from(""));
            }
            header.extend(requested_permissions_lines(
                &request.permissions,
                request.permission_origins.as_ref(),
            ));
            Box::new(crate::terminal_hyperlinks::HyperlinkText::new(header))
        }
        ApprovalRequest::ApplyPatch(request) => super::apply_patch_header::build_header(request),
        ApprovalRequest::McpElicitation(request) => {
            let mut lines = Vec::new();
            if let Some(thread_label) = &request.thread_label {
                lines.push(Line::from(vec![
                    "Thread: ".into(),
                    thread_label.clone().bold(),
                ]));
                lines.push(Line::from(""));
            }
            lines.extend([
                Line::from(vec![
                    "Server: ".into(),
                    crate::app_server_approval_conversions::mcp_server_label(
                        &request.server_name,
                        request.environment_id.as_deref(),
                    )
                    .bold(),
                ]),
                Line::from(""),
                Line::from(escape_untrusted(&request.message).into_owned()),
            ]);
            Box::new(crate::terminal_hyperlinks::HyperlinkText::new(lines))
        }
    }
}

#[derive(Clone)]
enum ApprovalDecision {
    Command(CommandExecutionApprovalDecision),
    /// Answers like `Command`, and keeps the answer for the rest of the session.
    RememberCommand {
        decision: CommandExecutionApprovalDecision,
        verdict: Verdict,
    },
    /// Approves the command and remembers these prefixes of its tools for the session;
    /// none means the exact command line.
    RememberPrefixes {
        prefixes: Vec<Vec<String>>,
    },
    FileChange(FileChangeApprovalDecision),
    Permissions(PermissionsDecision),
    McpElicitation(McpServerElicitationAction),
}

#[derive(Clone, Copy)]
enum PermissionsDecision {
    GrantForTurn,
    GrantForTurnWithStrictAutoReview,
    GrantForSession,
    /// The folders the requested paths are in, for the session.
    GrantFoldersForSession,
    Deny,
}

#[derive(Clone)]
struct ApprovalOption {
    label: String,
    decision: ApprovalDecision,
    shortcuts: Vec<KeyBinding>,
}

fn command_decision_to_review_decision(
    decision: &CommandExecutionApprovalDecision,
) -> ReviewDecision {
    match decision {
        CommandExecutionApprovalDecision::Accept => ReviewDecision::Approved,
        CommandExecutionApprovalDecision::AcceptForSession
        | CommandExecutionApprovalDecision::AcceptPrefixesForSession { .. } => {
            ReviewDecision::ApprovedForSession
        }
        CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
            execpolicy_amendment,
        } => ReviewDecision::ApprovedExecpolicyAmendment {
            proposed_execpolicy_amendment: execpolicy_amendment.clone().into_core(),
        },
        CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
            network_policy_amendment,
        } => ReviewDecision::NetworkPolicyAmendment {
            network_policy_amendment: network_policy_amendment.clone().into_core(),
        },
        CommandExecutionApprovalDecision::Decline => ReviewDecision::Denied,
        CommandExecutionApprovalDecision::Cancel => ReviewDecision::Abort,
    }
}

/// boa-codex: the "don't ask again" options for a command that can be split into tools:
/// this exact command, and then one option per depth at which the tool the prompt is
/// about can be approved, widest first (`aws`, `aws ssm`, `aws ssm get-command-invocation`,
/// `... --profile dev`). Other tools of the command that are not approved yet go along
/// under their default scope and are named in the label. `None` when the command can
/// only be remembered word for word; the single session option says so then.
fn prefix_options(
    command: &[String],
    network: bool,
    remembered: Option<(ThreadId, &str)>,
    keymap: &ApprovalKeymap,
) -> Option<Vec<ApprovalOption>> {
    use codex_shell_command::session_scope::session_tool_uses;
    use codex_shell_command::session_scope::tool_scopes_label;

    let uses = match remembered {
        Some((thread_id, cwd)) => {
            approval_ledger::tools_to_approve(thread_id, command, cwd, network)
        }
        None => session_tool_uses(command, network),
    }?;
    // Nothing to choose for builtins and filters: the prompt is about a path then.
    if uses.iter().all(|tool_use| tool_use.harmless) {
        return None;
    }
    let (tool, others) = uses.split_first()?;
    let access = if network { " with network access" } else { "" };
    // A `curl` that only reads from this machine: "this API only", and for a single
    // pipeline headed by it, "this API piped into anything, up to a classifier verdict".
    if tool.url {
        return Some(url_options(command, tool, access, keymap));
    }
    // Each other tool once, by what is remembered for it.
    let mut other_scopes: Vec<Vec<String>> = Vec::new();
    for other in others {
        let scope = other.default_scope();
        if scope != tool.default_scope() && !other_scopes.contains(&scope) {
            other_scopes.push(scope);
        }
    }
    let others = other_scopes;
    let also = if others.is_empty() {
        String::new()
    } else {
        format!(" and [{}]", escape_untrusted(&tool_scopes_label(&others)))
    };
    let mut options = vec![ApprovalOption {
        label: format!("Yes, and don't ask again for this exact command{access} in this session"),
        decision: ApprovalDecision::RememberPrefixes {
            prefixes: Vec::new(),
        },
        shortcuts: Vec::new(),
    }];
    let default_scope = tool.default_scope();
    for prefix in tool.ladder() {
        // What the answer will remember, spelled as the command spells it: an invisible
        // character in a tool name has to be readable in the option, too.
        let shown =
            escape_untrusted(&tool_scopes_label(std::slice::from_ref(&prefix))).into_owned();
        // Too long or multi-line to read in a list: the narrower options stop here.
        if shown.chars().count() > 80 || shown.contains('\n') {
            break;
        }
        options.push(ApprovalOption {
            label: format!(
                "Yes, and don't ask again for [{shown} ...]{also}{access} in this session"
            ),
            shortcuts: if prefix == default_scope {
                keymap.approve_for_session.clone()
            } else {
                Vec::new()
            },
            decision: ApprovalDecision::RememberPrefixes {
                prefixes: std::iter::once(prefix).chain(others.iter().cloned()).collect(),
            },
        });
    }
    Some(options)
}

/// boa-codex: the "don't ask again" options for a prompt about a `curl` that only reads from
/// this machine, after "this exact command":
/// - one option per depth of its URL that remembers that `curl` prefix and nothing else of
///   the command, so whatever comes after a `|`, `;` or `&&` asks again;
/// - when the command is one pipeline headed by that `curl`
///   (`codex_shell_command::session_scope::pipe_head`), three options at the default depth
///   that let a later such pipeline run without asking, whatever its stages, while the
///   classifier says `[YES]`, `[YES]` or `[CHECK]`, or anything. Anything after the
///   pipeline (`;`, `&&`, `||`, `&`) still asks.
fn url_options(
    command: &[String],
    tool: &codex_shell_command::session_scope::ToolUse,
    access: &str,
    keymap: &ApprovalKeymap,
) -> Vec<ApprovalOption> {
    use codex_shell_command::session_scope::ONLY_CHOSEN;
    use codex_shell_command::session_scope::PIPE_ALWAYS;
    use codex_shell_command::session_scope::PIPE_IF_CHECK;
    use codex_shell_command::session_scope::PIPE_IF_YES;
    use codex_shell_command::session_scope::pipe_head;
    use codex_shell_command::session_scope::scope_label;

    let mut options = vec![ApprovalOption {
        label: format!("Yes, and don't ask again for this exact command{access} in this session"),
        decision: ApprovalDecision::RememberPrefixes {
            prefixes: Vec::new(),
        },
        shortcuts: Vec::new(),
    }];
    let default_scope = tool.default_scope();
    let shown = |prefix: &[String]| escape_untrusted(&scope_label(prefix)).into_owned();
    for prefix in tool.ladder() {
        let label = shown(&prefix);
        if label.chars().count() > 80 || label.contains('\n') {
            break;
        }
        options.push(ApprovalOption {
            label: format!(
                "Yes, and don't ask again for [{label} ...]{access} in this session; \
                 anything after it asks again"
            ),
            shortcuts: if prefix == default_scope {
                keymap.approve_for_session.clone()
            } else {
                Vec::new()
            },
            decision: ApprovalDecision::RememberPrefixes {
                prefixes: vec![prefix, vec![ONLY_CHOSEN.to_string()]],
            },
        });
    }
    let label = shown(&default_scope);
    if pipe_head(command).is_some() && label.chars().count() <= 80 && !label.contains('\n') {
        for (marker, verdicts) in [
            (PIPE_IF_YES, "while the classifier says [YES]"),
            (PIPE_IF_CHECK, "while the classifier says [YES] or [CHECK]"),
            (PIPE_ALWAYS, "whatever the classifier says"),
        ] {
            options.push(ApprovalOption {
                label: format!(
                    "Yes, and in this session run [{label} ...] piped into anything{access} \
                     without asking, {verdicts}; anything after the pipeline asks again"
                ),
                shortcuts: Vec::new(),
                decision: ApprovalDecision::RememberPrefixes {
                    prefixes: vec![std::iter::once(marker.to_string())
                        .chain(default_scope.iter().cloned())
                        .collect()],
                },
            });
        }
    }
    options
}

#[cfg(test)]
fn exec_options(
    command: &[String],
    available_decisions: &[CommandExecutionApprovalDecision],
    network_approval_context: Option<&NetworkApprovalContext>,
    additional_permissions: Option<&AdditionalPermissionProfile>,
    keymap: &ApprovalKeymap,
) -> Vec<ApprovalOption> {
    exec_options_for(
        command,
        available_decisions,
        network_approval_context,
        additional_permissions,
        keymap,
        /*remembered*/ None,
        /*split_into_tools*/ true,
    )
}

/// `remembered` is the thread and directory of the request, to leave out of the options
/// the tools an earlier answer already covers. `split_into_tools` is false for a request
/// that is not a shell command (input to a running one).
fn exec_options_for(
    command: &[String],
    available_decisions: &[CommandExecutionApprovalDecision],
    network_approval_context: Option<&NetworkApprovalContext>,
    additional_permissions: Option<&AdditionalPermissionProfile>,
    keymap: &ApprovalKeymap,
    remembered: Option<(ThreadId, &str)>,
    split_into_tools: bool,
) -> Vec<ApprovalOption> {
    let wants_network =
        additional_permissions.is_some_and(|permissions| permissions.network.is_some());
    let mut options: Vec<ApprovalOption> = available_decisions
        .iter()
        .flat_map(|decision| match decision {
            // boa-codex: a command that can be split into tools gets one option per
            // depth it can be approved at, instead of the single session option.
            CommandExecutionApprovalDecision::AcceptForSession
                if split_into_tools && network_approval_context.is_none() =>
            {
                prefix_options(command, wants_network, remembered, keymap)
            }
            _ => None,
        }
        .unwrap_or_else(|| {
            single_exec_option(
                decision,
                command,
                network_approval_context,
                additional_permissions,
                keymap,
            )
            .into_iter()
            .collect()
        }))
        .collect();
    // A refusal is kept under the same name an approval would remember, so that the ledger
    // says the same thing about the command as the answer does.
    add_refusal_options(
        &mut options,
        command,
        network_approval_context,
        keymap,
        wants_network,
    );
    options
}

fn single_exec_option(
    decision: &CommandExecutionApprovalDecision,
    command: &[String],
    network_approval_context: Option<&NetworkApprovalContext>,
    additional_permissions: Option<&AdditionalPermissionProfile>,
    keymap: &ApprovalKeymap,
) -> Option<ApprovalOption> {
    match decision {
            CommandExecutionApprovalDecision::Accept => Some(ApprovalOption {
                label: if network_approval_context.is_some() {
                    "Yes, just this once".to_string()
                } else {
                    "Yes, proceed".to_string()
                },
                decision: ApprovalDecision::Command(CommandExecutionApprovalDecision::Accept),
                shortcuts: keymap.approve.clone(),
            }),
            CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
                execpolicy_amendment,
            } => {
                let rendered_prefix = strip_bash_lc_and_escape(&execpolicy_amendment.command);
                if rendered_prefix.contains('\n') || rendered_prefix.contains('\r') {
                    return None;
                }

                Some(ApprovalOption {
                    label: format!(
                        "Yes, and don't ask again for commands that start with `{rendered_prefix}`"
                    ),
                    decision: ApprovalDecision::Command(
                        CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
                            execpolicy_amendment: execpolicy_amendment.clone(),
                        },
                    ),
                    shortcuts: keymap.approve_for_prefix.clone(),
                })
            }
            CommandExecutionApprovalDecision::AcceptForSession => {
                let scope =
                    approval_ledger::scope_label(command, wants_network(additional_permissions));
                let label = if network_approval_context.is_some() {
                    "Yes, and allow this host for this conversation".to_string()
                } else if additional_permissions
                    .is_some_and(|permissions| permissions.network.is_some())
                {
                    format!(
                        "Yes, and don't ask again for {scope} with network access in this session"
                    )
                } else if additional_permissions.is_some() {
                    "Yes, and allow these permissions for this session".to_string()
                } else {
                    format!("Yes, and don't ask again for {scope} in this session")
                };
                Some(ApprovalOption {
                    label,
                    decision: if network_approval_context.is_some() {
                        ApprovalDecision::Command(
                            CommandExecutionApprovalDecision::AcceptForSession,
                        )
                    } else {
                        ApprovalDecision::RememberCommand {
                            decision: CommandExecutionApprovalDecision::AcceptForSession,
                            verdict: Verdict::Approved,
                        }
                    },
                    shortcuts: keymap.approve_for_session.clone(),
                })
            }
            CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                network_policy_amendment,
            } => {
                let (label, shortcuts) = match network_policy_amendment.action {
                    NetworkPolicyRuleAction::Allow => (
                        "Yes, and allow this host in the future".to_string(),
                        keymap.approve_for_prefix.clone(),
                    ),
                    NetworkPolicyRuleAction::Deny => (
                        "No, and block this host in the future".to_string(),
                        keymap.deny.clone(),
                    ),
                };
                Some(ApprovalOption {
                    label,
                    decision: ApprovalDecision::Command(
                        CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                            network_policy_amendment: network_policy_amendment.clone(),
                        },
                    ),
                    shortcuts,
                })
            }
            CommandExecutionApprovalDecision::Decline => Some(ApprovalOption {
                label: "No, continue without running it".to_string(),
                decision: ApprovalDecision::Command(CommandExecutionApprovalDecision::Decline),
                shortcuts: keymap.deny.clone(),
            }),
            CommandExecutionApprovalDecision::Cancel => Some(ApprovalOption {
                label: "No, and tell Codex what to do differently".to_string(),
                decision: ApprovalDecision::Command(CommandExecutionApprovalDecision::Cancel),
                shortcuts: keymap.decline.clone(),
            }),
            // Only ever built here, by `prefix_options`; never offered by the core.
            CommandExecutionApprovalDecision::AcceptPrefixesForSession { .. } => None,
    }
}

fn add_refusal_options(
    options: &mut Vec<ApprovalOption>,
    command: &[String],
    network_approval_context: Option<&NetworkApprovalContext>,
    keymap: &ApprovalKeymap,
    network: bool,
) {
    // boa-codex: a refusal can be kept for the session too. The answer sent is a plain
    // refusal; the TUI keeps the "always" and answers the same request itself next time.
    if network_approval_context.is_none() {
        let scope = approval_ledger::scope_label(command, network);
        let has_decline = options.iter().any(|option| {
            matches!(
                option.decision,
                ApprovalDecision::Command(CommandExecutionApprovalDecision::Decline)
            )
        });
        let at = options
            .iter()
            .position(|option| {
                matches!(
                    option.decision,
                    ApprovalDecision::Command(CommandExecutionApprovalDecision::Cancel)
                )
            })
            .unwrap_or(options.len());
        let mut refusals = Vec::new();
        if !has_decline {
            refusals.push(ApprovalOption {
                label: "No, continue without running it".to_string(),
                decision: ApprovalDecision::Command(CommandExecutionApprovalDecision::Decline),
                shortcuts: keymap.deny.clone(),
            });
        }
        refusals.push(ApprovalOption {
            label: format!("No, and don't ask again for {scope} in this session"),
            decision: ApprovalDecision::RememberCommand {
                decision: CommandExecutionApprovalDecision::Decline,
                verdict: Verdict::Rejected,
            },
            shortcuts: Vec::new(),
        });
        options.splice(at..at, refusals);
    }
}

/// boa-codex: what an approval prompt shows of `additional_permissions`: every permission
/// on a line of its own, with its origin when `origins` names one.
fn permission_display_input(
    additional_permissions: &AdditionalPermissionProfile,
    origins: Option<&PermissionOrigins>,
) -> PermissionDisplayInput {
    let wants_network = additional_permissions
        .network
        .as_ref()
        .and_then(|network| network.enabled)
        .unwrap_or(false);
    let mut input = PermissionDisplayInput {
        network: wants_network.then(|| {
            origins
                .and_then(|origins| origins.network)
                .map(codex_app_server_protocol::PermissionOrigin::to_core)
        }),
        ..Default::default()
    };
    let entries = additional_permissions
        .file_system
        .as_ref()
        .and_then(|file_system| file_system.entries.as_ref())
        .into_iter()
        .flatten();
    for entry in entries {
        let label = match &entry.path {
            // The prompt shows the path escaped; the origin lookup below still matches
            // the path exactly as it was sent.
            FileSystemPath::Path { path } => escape_untrusted(path.as_str()).into_owned(),
            FileSystemPath::GlobPattern { pattern } => {
                format!("glob {}", escape_untrusted(pattern))
            }
            FileSystemPath::Special { value } => special_path_label(value),
        };
        // An origin is matched on the access and the path; anything else has none.
        let origin = |write: bool| match &entry.path {
            FileSystemPath::Path { path } => origins.and_then(|origins| {
                origins
                    .file_system
                    .iter()
                    .find(|origin| origin.write == write && origin.path.as_str() == path.as_str())
                    .map(|origin| origin.origin.to_core())
            }),
            FileSystemPath::GlobPattern { .. } | FileSystemPath::Special { .. } => None,
        };
        match entry.access {
            FileSystemAccessMode::Read => input.reads.push((label, origin(false))),
            FileSystemAccessMode::Write => input.writes.push((label, origin(true))),
            FileSystemAccessMode::Deny => input.denied_reads.push(label),
        }
    }
    input
}

/// boa-codex: the permissions block as styled lines. The text, order and folding are
/// decided by `codex_protocol::permission_display`; this only adds the styles: what is
/// new in green and bold, what is already allowed dimmed, the rest in the accent colour.
pub(crate) fn permission_block_lines(input: &PermissionDisplayInput) -> Vec<Line<'static>> {
    permission_display_rows(input)
        .into_iter()
        .map(|row| {
            let style = |text: String| -> Span<'static> {
                match row.emphasis {
                    PermissionRowEmphasis::Plain => text.into(),
                    PermissionRowEmphasis::New => text.green().bold(),
                    PermissionRowEmphasis::Accent => text.fg(crate::style::accent_color()),
                    PermissionRowEmphasis::Dim => text.dim(),
                }
            };
            let mut spans = vec![style(row.label.clone())];
            if let Some(tag) = row.tag {
                spans.push(" ".repeat(row.padding).into());
                spans.push(style(tag.to_string()));
            }
            Line::from(spans)
        })
        .collect()
}

pub(crate) fn additional_permissions_lines(
    additional_permissions: &AdditionalPermissionProfile,
    origins: Option<&PermissionOrigins>,
) -> Vec<Line<'static>> {
    permission_block_lines(&permission_display_input(additional_permissions, origins))
}

pub(crate) fn requested_permissions_lines(
    permissions: &RequestPermissionProfile,
    origins: Option<&PermissionOrigins>,
) -> Vec<Line<'static>> {
    let permissions =
        crate::app_server_approval_conversions::granted_permission_profile_from_request(
            permissions.clone(),
        );
    additional_permissions_lines(
        &AdditionalPermissionProfile {
            network: permissions.network,
            file_system: permissions.file_system,
        },
        origins,
    )
}

fn special_path_label(value: &FileSystemSpecialPath) -> String {
    match value {
        FileSystemSpecialPath::Root => ":root".to_string(),
        FileSystemSpecialPath::Minimal => ":minimal".to_string(),
        FileSystemSpecialPath::ProjectRoots { subpath } => path_label(":workspace_roots", subpath),
        FileSystemSpecialPath::Tmpdir => ":tmpdir".to_string(),
        FileSystemSpecialPath::SlashTmp => "/tmp".to_string(),
        FileSystemSpecialPath::Unknown { path, subpath } => path_label(path, subpath),
    }
}

fn path_label(base: &str, subpath: &Option<LegacyAppPathString>) -> String {
    match subpath {
        Some(subpath) => format!("{base}/{}", escape_untrusted(subpath.as_str())),
        None => base.to_string(),
    }
}

fn patch_options(keymap: &ApprovalKeymap) -> Vec<ApprovalOption> {
    vec![
        ApprovalOption {
            label: "Yes, proceed".to_string(),
            decision: ApprovalDecision::FileChange(FileChangeApprovalDecision::Accept),
            shortcuts: keymap.approve.clone(),
        },
        ApprovalOption {
            label: "Yes, and don't ask again for these files".to_string(),
            decision: ApprovalDecision::FileChange(FileChangeApprovalDecision::AcceptForSession),
            shortcuts: keymap.approve_for_session.clone(),
        },
        ApprovalOption {
            label: "No, and tell Codex what to do differently".to_string(),
            decision: ApprovalDecision::FileChange(FileChangeApprovalDecision::Cancel),
            shortcuts: keymap.decline.clone(),
        },
    ]
}

/// `folders` is what "the whole folder" would open for this request, see
/// `cwd_confinement::folder_grants`; `None` when there is no such answer.
fn permissions_options(
    keymap: &ApprovalKeymap,
    folders: Option<&codex_protocol::models::FileSystemPermissions>,
) -> Vec<ApprovalOption> {
    let deny_shortcuts = keymap
        .deny
        .iter()
        .copied()
        .filter(|shortcut| shortcut.parts() != (KeyCode::Esc, KeyModifiers::NONE))
        .collect();

    let mut options = vec![
        ApprovalOption {
            label: "Yes, grant these permissions for this turn".to_string(),
            decision: ApprovalDecision::Permissions(PermissionsDecision::GrantForTurn),
            shortcuts: keymap.approve.clone(),
        },
        ApprovalOption {
            label: "Yes, grant for this turn with strict auto review".to_string(),
            decision: ApprovalDecision::Permissions(
                PermissionsDecision::GrantForTurnWithStrictAutoReview,
            ),
            shortcuts: vec![key_hint::plain(KeyCode::Char('r'))],
        },
        ApprovalOption {
            label: "Yes, grant these permissions for this session".to_string(),
            decision: ApprovalDecision::Permissions(PermissionsDecision::GrantForSession),
            shortcuts: keymap.approve_for_session.clone(),
        },
        ApprovalOption {
            label: "No, continue without permissions".to_string(),
            decision: ApprovalDecision::Permissions(PermissionsDecision::Deny),
            shortcuts: deny_shortcuts,
        },
    ];
    // boa-codex: while confined to the cwd every grant lasts for the session, so
    // do not offer a per-turn one; the approve key moves to the session grant.
    if codex_protocol::cwd_confinement::active().is_some() {
        options.retain(|option| {
            !matches!(
                option.decision,
                ApprovalDecision::Permissions(PermissionsDecision::GrantForTurn)
            )
        });
        for option in &mut options {
            if matches!(
                option.decision,
                ApprovalDecision::Permissions(PermissionsDecision::GrantForSession)
            ) {
                option.shortcuts.extend(keymap.approve.clone());
            }
        }
        // boa-codex: a program that writes a new file every time (a cache, a log
        // folder) would ask about each one. The folder the files are in can be granted
        // instead, right after the answer for the paths themselves.
        if let Some(folders) = folders {
            let names: Vec<String> = folders
                .entries
                .iter()
                .filter_map(|entry| match &entry.path {
                    codex_protocol::permissions::FileSystemPath::Path { path } => {
                        Some(format!("{}/", path.to_abs_path().ok()?.as_path().display()))
                    }
                    _ => None,
                })
                .collect();
            let at = options
                .iter()
                .position(|option| {
                    matches!(
                        option.decision,
                        ApprovalDecision::Permissions(PermissionsDecision::GrantForSession)
                    )
                })
                .map_or(options.len(), |index| index + 1);
            options.insert(
                at,
                ApprovalOption {
                    label: format!(
                        "Yes, grant the whole {} {} for this session",
                        if names.len() == 1 { "folder" } else { "folders" },
                        names.join(", ")
                    ),
                    decision: ApprovalDecision::Permissions(
                        PermissionsDecision::GrantFoldersForSession,
                    ),
                    shortcuts: vec![key_hint::plain(KeyCode::Char('f'))],
                },
            );
        }
    }
    options
}

/// Build MCP elicitation options with stable cancellation semantics.
///
/// `Esc` is always treated as cancel for elicitation prompts, even if users
/// customize `decline`/`cancel` bindings. We keep this as a hard contract so
/// dismissal remains a safe abort path and never silently maps to "continue
/// without requested info." Any decline/cancel overlap is removed from the
/// decline option in elicitation mode to preserve this invariant.
fn elicitation_options(keymap: &ApprovalKeymap) -> Vec<ApprovalOption> {
    let mut cancel_shortcuts = vec![key_hint::plain(KeyCode::Esc)];
    for shortcut in &keymap.cancel {
        if !cancel_shortcuts.contains(shortcut) {
            cancel_shortcuts.push(*shortcut);
        }
    }

    let decline_shortcuts: Vec<KeyBinding> = keymap
        .decline
        .iter()
        .copied()
        .filter(|shortcut| !cancel_shortcuts.contains(shortcut))
        .collect();

    vec![
        ApprovalOption {
            label: "Yes, provide the requested info".to_string(),
            decision: ApprovalDecision::McpElicitation(McpServerElicitationAction::Accept),
            shortcuts: keymap.approve.clone(),
        },
        ApprovalOption {
            label: "No, but continue without it".to_string(),
            decision: ApprovalDecision::McpElicitation(McpServerElicitationAction::Decline),
            shortcuts: decline_shortcuts,
        },
        ApprovalOption {
            label: "Cancel this request".to_string(),
            decision: ApprovalDecision::McpElicitation(McpServerElicitationAction::Cancel),
            shortcuts: cancel_shortcuts,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_event::AppEvent;
    use crate::keymap::RuntimeKeymap;
    use codex_app_server_protocol::AdditionalFileSystemPermissions;
    use codex_app_server_protocol::AdditionalNetworkPermissions;
    use codex_app_server_protocol::ExecPolicyAmendment;
    use codex_app_server_protocol::FileSystemPermissionOrigin;
    use codex_app_server_protocol::FileSystemSandboxEntry;
    use codex_app_server_protocol::NetworkApprovalProtocol;
    use codex_app_server_protocol::PermissionOrigin;
    use codex_app_server_protocol::NetworkPolicyAmendment;
    use codex_config::types::KeybindingSpec;
    use codex_config::types::KeybindingsSpec;
    use codex_config::types::TuiKeymap;
    use codex_protocol::approvals::RiskLevel;
    use codex_protocol::models::FileSystemPermissions;
    use codex_protocol::models::NetworkPermissions;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use codex_utils_absolute_path::test_support::PathExt;
    use codex_utils_absolute_path::test_support::test_path_buf;
    use crossterm::event::KeyModifiers;
    use insta::assert_snapshot;
    use pretty_assertions::assert_eq;
    use ratatui::style::Color;
    use ratatui::style::Modifier;
    use tokio::sync::mpsc::unbounded_channel;

    fn absolute_path(path: &str) -> AbsolutePathBuf {
        AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
    }

    fn render_overlay_lines(view: &ApprovalOverlay, width: u16) -> String {
        let height = view.desired_height(width);
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        view.render(Rect::new(0, 0, width, height), &mut buf);
        (0..buf.area.height)
            .map(|row| {
                (0..buf.area.width)
                    .map(|col| buf[(col, row)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_history_cell_lines(
        cell: &dyn crate::history_cell::HistoryCell,
        width: u16,
    ) -> Vec<String> {
        cell.display_lines(width)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn normalize_snapshot_paths(rendered: String) -> String {
        [
            (absolute_path("/tmp/readme.txt"), "/tmp/readme.txt"),
            (absolute_path("/tmp/out.txt"), "/tmp/out.txt"),
        ]
        .into_iter()
        .fold(rendered, |rendered, (path, normalized)| {
            rendered.replace(&path.display().to_string(), normalized)
        })
    }

    fn make_overlay(
        request: ApprovalRequest,
        app_event_tx: AppEventSender,
        features: Features,
    ) -> ApprovalOverlay {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        make_overlay_with_keymap(
            request,
            app_event_tx,
            features,
            keymap.approval,
            keymap.list,
        )
    }

    fn make_overlay_with_keymap(
        request: ApprovalRequest,
        app_event_tx: AppEventSender,
        features: Features,
        approval_keymap: ApprovalKeymap,
        list_keymap: ListKeymap,
    ) -> ApprovalOverlay {
        ApprovalOverlay::new(
            request,
            app_event_tx,
            features,
            approval_keymap,
            list_keymap,
        )
    }

    fn make_exec_request() -> ApprovalRequest {
        ApprovalRequest::Exec(ExecApprovalRequest {
            kind: Default::default(),
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".to_string(),
            environment_id: None,
            command: vec!["echo".to_string(), "hi".to_string()],
            reason: Some("reason".to_string()),
            available_decisions: vec![
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::Cancel,
            ],
            network_approval_context: None,
            permission_origins: None,
            additional_permissions: None,
            cwd: None,
            risk: None,
        })
    }

    fn make_permissions_request() -> ApprovalRequest {
        ApprovalRequest::Permissions(PermissionsApprovalRequest {
            thread_id: ThreadId::new(),
            thread_label: None,
            call_id: "test".to_string(),
            environment_id: None,
            reason: Some("need workspace access".to_string()),
            permission_origins: None,
            permissions: RequestPermissionProfile {
                network: Some(NetworkPermissions {
                    enabled: Some(true),
                }),
                file_system: Some(FileSystemPermissions::from_read_write_roots(
                    Some(vec![absolute_path("/tmp/readme.txt")]),
                    Some(vec![absolute_path("/tmp/out.txt")]),
                )),
            },
        })
    }

    fn make_elicitation_request() -> ApprovalRequest {
        ApprovalRequest::McpElicitation(McpElicitationApprovalRequest {
            environment_id: None,
            thread_id: ThreadId::new(),
            thread_label: None,
            server_name: "test-server".to_string(),
            request_id: RequestId::String("request-1".to_string()),
            message: "Need more information".to_string(),
        })
    }

    #[test]
    fn approval_shortcuts_display_chords_in_configured_order() {
        let chord = crate::key_hint::ShortcutHint::Chord {
            prefix: key_hint::ctrl(KeyCode::Char('x')),
            completion: key_hint::plain(KeyCode::Char('y')),
        };
        let single = crate::key_hint::ShortcutHint::Single(key_hint::plain(KeyCode::Char('y')));
        let binding = |spec: &str| KeybindingSpec(spec.to_string());
        for (specs, expected_shortcut) in [
            (KeybindingsSpec::One(binding("ctrl-x y")), chord),
            (
                KeybindingsSpec::Many(vec![binding("y"), binding("ctrl-x y")]),
                single,
            ),
            (
                KeybindingsSpec::Many(vec![binding("ctrl-x y"), binding("y")]),
                chord,
            ),
        ] {
            let mut config = TuiKeymap::default();
            config.approval.approve = Some(specs);
            let keymap = RuntimeKeymap::from_config(&config).expect("valid approval keymap");
            let request = make_exec_request();
            let (_, params) = ApprovalOverlay::build_options(
                &request,
                build_header(&request),
                &Features::with_defaults(),
                &keymap.approval,
                &keymap.list,
            );
            let approval = params
                .items
                .iter()
                // The answer word is a coloured prefix span; the name is what follows it.
                .find(|item| {
                    item.name == ", proceed"
                        && item.name_prefix_spans.first().is_some_and(|span| {
                            span.content == "Yes"
                                && span.style.fg == Some(ratatui::style::Color::Green)
                        })
                })
                .expect("approval selection");

            assert_eq!(approval.display_shortcut, Some(expected_shortcut));
            if matches!(
                expected_shortcut,
                crate::key_hint::ShortcutHint::Chord { .. }
            ) {
                let dispatch_token = keymap.approval.approve.last().expect("chord token");
                assert_eq!(
                    keymap
                        .approval
                        .hint_for_bindings(std::slice::from_ref(dispatch_token)),
                    Some(expected_shortcut)
                );
            }
        }
    }

    #[test]
    fn ctrl_c_aborts_and_clears_queue() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(make_exec_request(), tx, Features::with_defaults());
        view.enqueue_request(make_exec_request());
        assert_eq!(CancellationEvent::Handled, view.on_ctrl_c());
        assert!(view.queue.is_empty());
        assert!(view.is_complete());
    }

    #[test]
    fn configured_list_cancel_aborts_exec_approval() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut keymap = crate::keymap::RuntimeKeymap::defaults();
        keymap.list.cancel = vec![key_hint::plain(KeyCode::Char('q'))];
        let mut view = make_overlay_with_keymap(
            make_exec_request(),
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));

        assert!(view.is_complete());
        let mut decision = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ExecApproval { decision: d, .. },
                ..
            } = ev
            {
                decision = Some(d);
                break;
            }
        }
        assert_eq!(decision, Some(CommandExecutionApprovalDecision::Cancel));
    }

    #[test]
    fn configured_list_cancel_cancels_mcp_elicitation() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut keymap = crate::keymap::RuntimeKeymap::defaults();
        keymap.list.cancel = vec![key_hint::plain(KeyCode::Char('q'))];
        let mut view = make_overlay_with_keymap(
            make_elicitation_request(),
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));

        assert!(view.is_complete());
        let mut decision = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ResolveElicitation { decision: d, .. },
                ..
            } = ev
            {
                decision = Some(d);
                break;
            }
        }
        assert_eq!(decision, Some(McpServerElicitationAction::Cancel));
    }

    #[test]
    fn shortcut_triggers_selection() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(make_exec_request(), tx, Features::with_defaults());
        assert!(!view.is_complete());
        view.handle_key_event(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        // We expect at least one thread-scoped approval op message in the queue.
        let mut saw_op = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, AppEvent::SubmitThreadOp { .. }) {
                saw_op = true;
                break;
            }
        }
        assert!(saw_op, "expected approval decision to emit an op");
    }

    #[test]
    fn deny_shortcut_submits_denied_exec_decision() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id: ThreadId::new(),
                thread_label: None,
                id: "test".to_string(),
                environment_id: None,
                command: vec!["echo".to_string(), "hi".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::Decline,
                ],
                network_approval_context: None,
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

        let mut saw_denied = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ExecApproval { decision, .. },
                ..
            } = ev
            {
                assert_eq!(decision, CommandExecutionApprovalDecision::Decline);
                saw_denied = true;
                break;
            }
        }
        assert!(saw_denied, "expected deny shortcut to emit denied decision");
    }

    #[test]
    fn approval_headers_preserve_wrapped_url_destinations() {
        let url = "https://github.com/openai/codex/pull/12345?diff=split";
        for mut request in [
            make_exec_request(),
            make_permissions_request(),
            make_elicitation_request(),
            ApprovalRequest::ApplyPatch(ApplyPatchApprovalRequest {
                thread_id: ThreadId::new(),
                thread_label: None,
                id: "patch".into(),
                reason: None,
                cwd: absolute_path("/tmp"),
                changes: HashMap::new(),
                grant_root: None,
            }),
        ] {
            match &mut request {
                ApprovalRequest::Exec(request) => request.reason = Some(url.into()),
                ApprovalRequest::Permissions(request) => request.reason = Some(url.into()),
                ApprovalRequest::McpElicitation(request) => request.message = url.into(),
                ApprovalRequest::ApplyPatch(request) => request.reason = Some(url.into()),
            }
            let header = build_header(&request);
            let area = Rect::new(0, 0, 32, header.desired_height(/*width*/ 32));
            let mut buf = Buffer::empty(area);
            header.render(area, &mut buf);
            let linked = buf
                .content
                .iter()
                .filter(|cell| cell.symbol().contains("\x1b]8;;"))
                .map(|cell| {
                    assert!(cell.symbol().starts_with(&format!("\x1b]8;;{url}\x07")));
                    crate::terminal_hyperlinks::strip_osc8(cell.symbol())
                })
                .collect::<String>();
            assert_eq!(linked, url);
            if matches!(request, ApprovalRequest::Exec(_)) {
                let visible = buf
                    .content
                    .chunks(32)
                    .map(|row| {
                        row.iter()
                            .map(|cell| crate::terminal_hyperlinks::strip_osc8(cell.symbol()))
                            .collect::<String>()
                            .trim_end()
                            .to_owned()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                insta::assert_snapshot!("approval_header_wrapped_url", visible);
            }
        }
    }

    #[test]
    fn network_deny_shortcut_submits_policy_deny_decision() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let amendment = NetworkPolicyAmendment {
            host: "example.com".to_string(),
            action: NetworkPolicyRuleAction::Deny,
        };
        let mut view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id: ThreadId::new(),
                thread_label: None,
                id: "test".to_string(),
                environment_id: None,
                command: vec!["curl".to_string(), "https://example.com".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                        network_policy_amendment: amendment.clone(),
                    },
                ],
                network_approval_context: Some(NetworkApprovalContext {
                    host: "example.com".to_string(),
                    protocol: NetworkApprovalProtocol::Https,
                }),
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

        let mut saw_deny = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ExecApproval { decision, .. },
                ..
            } = ev
            {
                assert_eq!(
                    decision,
                    CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                        network_policy_amendment: amendment
                    }
                );
                saw_deny = true;
                break;
            }
        }
        assert!(
            saw_deny,
            "expected deny shortcut to emit network policy deny decision"
        );
    }

    #[test]
    fn resolved_request_dismisses_overlay_without_emitting_abort() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let request = make_exec_request();
        let thread_id = request.thread_id();
        let mut view = make_overlay(request, tx, Features::with_defaults());

        assert!(
            !view.dismiss_app_server_request(&ResolvedAppServerRequest::ExecApproval {
                thread_id: ThreadId::new().to_string(),
                id: "test".to_string(),
            })
        );
        assert!(!view.is_complete());
        assert!(
            view.dismiss_app_server_request(&ResolvedAppServerRequest::ExecApproval {
                thread_id: thread_id.to_string(),
                id: "test".to_string(),
            })
        );
        assert!(
            view.is_complete(),
            "resolved request should close the overlay"
        );
        assert!(
            rx.try_recv().is_err(),
            "dismissing a stale request should not emit an approval op"
        );
    }

    #[test]
    fn o_opens_source_thread_for_cross_thread_approval() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let thread_id = ThreadId::new();
        let mut view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id,
                thread_label: Some("Robie [explorer]".to_string()),
                id: "test".to_string(),
                environment_id: None,
                command: vec!["echo".to_string(), "hi".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::Cancel,
                ],
                network_approval_context: None,
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));

        let event = rx.try_recv().expect("expected select-agent-thread event");
        assert_eq!(
            matches!(event, AppEvent::SelectAgentThread(id) if id == thread_id),
            true
        );
    }

    #[test]
    fn configured_open_thread_shortcut_opens_source_thread() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let thread_id = ThreadId::new();
        let mut keymap = crate::keymap::RuntimeKeymap::defaults();
        keymap.approval.open_thread = vec![key_hint::plain(KeyCode::Char('x'))];
        let mut view = make_overlay_with_keymap(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id,
                thread_label: Some("Robie [explorer]".to_string()),
                id: "test".to_string(),
                environment_id: None,
                command: vec!["echo".to_string(), "hi".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::Cancel,
                ],
                network_approval_context: None,
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );

        view.handle_key_event(KeyEvent::new(
            KeyCode::Char('o'),
            /*modifiers*/ KeyModifiers::NONE,
        ));
        assert!(rx.try_recv().is_err());

        view.handle_key_event(KeyEvent::new(
            KeyCode::Char('x'),
            /*modifiers*/ KeyModifiers::NONE,
        ));
        let event = rx.try_recv().expect("expected select-agent-thread event");
        assert!(matches!(event, AppEvent::SelectAgentThread(id) if id == thread_id));
    }

    #[test]
    fn cross_thread_footer_hint_mentions_o_shortcut() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id: ThreadId::new(),
                thread_label: Some("Robie [explorer]".to_string()),
                id: "test".to_string(),
                environment_id: None,
                command: vec!["echo".to_string(), "hi".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::Cancel,
                ],
                network_approval_context: None,
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );

        assert_snapshot!(
            "approval_overlay_cross_thread_prompt",
            render_overlay_lines(&view, /*width*/ 80)
        );
    }

    #[test]
    fn exec_prefix_option_emits_execpolicy_amendment() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id: ThreadId::new(),
                thread_label: None,
                id: "test".to_string(),
                environment_id: None,
                command: vec!["echo".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
                        execpolicy_amendment: ExecPolicyAmendment {
                            command: vec!["echo".to_string()],
                        },
                    },
                    CommandExecutionApprovalDecision::Cancel,
                ],
                network_approval_context: None,
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );
        view.handle_key_event(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        let mut saw_op = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ExecApproval { decision, .. },
                ..
            } = ev
            {
                assert_eq!(
                    decision,
                    CommandExecutionApprovalDecision::AcceptWithExecpolicyAmendment {
                        execpolicy_amendment: ExecPolicyAmendment {
                            command: vec!["echo".to_string()],
                        }
                    }
                );
                saw_op = true;
                break;
            }
        }
        assert!(
            saw_op,
            "expected approval decision to emit an op with command prefix"
        );
    }

    #[test]
    fn network_deny_forever_shortcut_is_not_bound() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id: ThreadId::new(),
                thread_label: None,
                id: "test".to_string(),
                environment_id: None,
                command: vec!["curl".to_string(), "https://example.com".to_string()],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::AcceptForSession,
                    CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                        network_policy_amendment: NetworkPolicyAmendment {
                            host: "example.com".to_string(),
                            action: NetworkPolicyRuleAction::Allow,
                        },
                    },
                    CommandExecutionApprovalDecision::Cancel,
                ],
                network_approval_context: Some(NetworkApprovalContext {
                    host: "example.com".to_string(),
                    protocol: NetworkApprovalProtocol::Https,
                }),
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );
        view.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

        assert!(
            rx.try_recv().is_err(),
            "unexpected approval event emitted for hidden network deny shortcut"
        );
    }

    #[test]
    fn header_includes_command_snippet() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let command = vec!["echo".into(), "hello".into(), "world".into()];
        let exec_request = ApprovalRequest::Exec(ExecApprovalRequest {
            kind: Default::default(),
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".into(),
            environment_id: None,
            command,
            reason: None,
            available_decisions: vec![
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::Cancel,
            ],
            network_approval_context: None,
            permission_origins: None,
            additional_permissions: None,
            cwd: None,
            risk: None,
        });

        let view = make_overlay(exec_request, tx, Features::with_defaults());
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, view.desired_height(/*width*/ 80)));
        view.render(
            Rect::new(0, 0, 80, view.desired_height(/*width*/ 80)),
            &mut buf,
        );

        let rendered: Vec<String> = (0..buf.area.height)
            .map(|row| {
                (0..buf.area.width)
                    .map(|col| buf[(col, row)].symbol().to_string())
                    .collect()
            })
            .collect();
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("echo hello world")),
            "expected header to include command snippet, got {rendered:?}"
        );
    }

    #[test]
    fn network_exec_options_use_expected_labels_and_hide_execpolicy_amendment() {
        let network_context = NetworkApprovalContext {
            host: "example.com".to_string(),
            protocol: NetworkApprovalProtocol::Https,
        };
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let options = exec_options(
            &["curl".to_string()],
            &[
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::AcceptForSession,
                CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                    network_policy_amendment: NetworkPolicyAmendment {
                        host: "example.com".to_string(),
                        action: NetworkPolicyRuleAction::Allow,
                    },
                },
                CommandExecutionApprovalDecision::Cancel,
            ],
            Some(&network_context),
            /*additional_permissions*/ None,
            &keymap.approval,
        );

        let labels: Vec<String> = options.into_iter().map(|option| option.label).collect();
        assert_eq!(
            labels,
            vec![
                "Yes, just this once".to_string(),
                "Yes, and allow this host for this conversation".to_string(),
                "Yes, and allow this host in the future".to_string(),
                "No, and tell Codex what to do differently".to_string(),
            ]
        );
    }

    #[test]
    fn generic_exec_options_can_offer_allow_for_session() {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let options = exec_options(
            &["curl".to_string()],
            &[
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::AcceptForSession,
                CommandExecutionApprovalDecision::Cancel,
            ],
            /*network_approval_context*/ None,
            /*additional_permissions*/ None,
            &keymap.approval,
        );

        let labels: Vec<String> = options.into_iter().map(|option| option.label).collect();
        assert_eq!(
            labels,
            vec![
                "Yes, proceed".to_string(),
                "Yes, and don't ask again for [curl] in this session".to_string(),
                "No, continue without running it".to_string(),
                "No, and don't ask again for [curl] in this session".to_string(),
                "No, and tell Codex what to do differently".to_string(),
            ]
        );
    }

    fn session_label(command: &[&str]) -> String {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let command: Vec<String> = command.iter().map(ToString::to_string).collect();
        exec_options(
            &command,
            &[CommandExecutionApprovalDecision::AcceptForSession],
            /*network_approval_context*/ None,
            /*additional_permissions*/ None,
            &keymap.approval,
        )
        .remove(0)
        .label
    }

    /// Labels of the "Yes, and don't ask again" options, `(a)` marking the one on the key.
    fn session_labels(script: &str, network: bool) -> Vec<String> {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let permissions = AdditionalPermissionProfile {
            network: Some(
                NetworkPermissions {
                    enabled: Some(true),
                }
                .into(),
            ),
            file_system: None,
        };
        exec_options(
            &["bash".to_string(), "-lc".to_string(), script.to_string()],
            &[CommandExecutionApprovalDecision::AcceptForSession],
            /*network_approval_context*/ None,
            network.then_some(&permissions),
            &keymap.approval,
        )
        .into_iter()
        .filter(|option| option.label.starts_with("Yes"))
        .map(|option| {
            let label = option
                .label
                .trim_start_matches("Yes, and don't ask again for ")
                .trim_end_matches(" in this session")
                .to_string();
            if option.shortcuts.is_empty() {
                label
            } else {
                format!("{label} (a)")
            }
        })
        .collect()
    }

    /// A loopback `curl`: "this API only" per depth, and for one pipeline headed by it, the
    /// three classifier levels at the default depth. Nothing else of the command rides along.
    #[test]
    fn a_loopback_curl_offers_api_only_and_pipeline_levels() {
        let script = "curl -s 'http://localhost:8188/object_info/KSampler' 2>/dev/null | \
                      python3 -c \"print(1)\" 2>/dev/null";
        assert_eq!(
            session_labels(script, /*network*/ true),
            vec![
                "this exact command with network access",
                "[curl http://localhost:8188 ...] with network access in this session; anything after it asks again",
                "[curl http://localhost:8188/object_info ...] with network access in this session; anything after it asks again (a)",
                "[curl http://localhost:8188/object_info/KSampler ...] with network access in this session; anything after it asks again",
                "Yes, and in this session run [curl http://localhost:8188/object_info ...] piped into anything with network access without asking, while the classifier says [YES]; anything after the pipeline asks again",
                "Yes, and in this session run [curl http://localhost:8188/object_info ...] piped into anything with network access without asking, while the classifier says [YES] or [CHECK]; anything after the pipeline asks again",
                "Yes, and in this session run [curl http://localhost:8188/object_info ...] piped into anything with network access without asking, whatever the classifier says; anything after the pipeline asks again",
            ]
        );
        // Not one pipeline: "this API only", no pipeline levels.
        let labels = session_labels(
            "curl -s http://localhost:8188/object_info | python3 -c \"print(1)\" && ls",
            /*network*/ true,
        );
        assert!(labels.iter().all(|label| !label.contains("piped into anything")), "{labels:?}");
    }

    #[test]
    fn a_tool_can_be_approved_at_several_depths() {
        assert_eq!(
            session_labels("cargo build --release", /*network*/ false),
            vec![
                "this exact command",
                "[cargo ...]",
                "[cargo build ...] (a)",
                "[cargo build --release ...]",
            ]
        );
        assert_eq!(
            session_labels(
                "sleep 35; AWS_EC2_METADATA_DISABLED=true aws ssm get-command-invocation \
                 --profile henrik-sso-dev --region us-west-2 --command-id 2a9f --output text \
                 2>&1 | tee ~/AWS/tmp/out.txt",
                /*network*/ true
            ),
            vec![
                "this exact command with network access",
                "[aws --profile henrik-sso-dev ...] with network access",
                "[aws --profile henrik-sso-dev ssm ...] with network access (a)",
                "[aws --profile henrik-sso-dev ssm get-command-invocation ...] with network access",
                "[aws --profile henrik-sso-dev ssm get-command-invocation --region us-west-2 ...] with network access",
            ]
        );
        // The other tools of the command go along under their default scope.
        assert_eq!(
            session_labels("python3 x.py && aws ssm list-commands | sed -n 1p", /*network*/ false),
            vec![
                "this exact command",
                "[python3 ...] and [aws ssm, sed] (a)",
            ]
        );
    }

    #[test]
    fn the_new_part_of_a_tool_is_told_apart_from_what_is_approved() {
        let thread_id = ThreadId::new();
        let shell = |script: &str| vec!["bash".to_string(), "-lc".to_string(), script.to_string()];
        let rendered = |script: &str| -> Vec<Vec<(String, bool, bool)>> {
            new_tool_lines(thread_id, &shell(script), "/w", /*network*/ false)
                .into_iter()
                .map(|line| {
                    line.spans
                        .into_iter()
                        .map(|span| {
                            (
                                span.content.to_string(),
                                span.style.add_modifier.contains(ratatui::style::Modifier::DIM),
                                span.style.fg == Some(ratatui::style::Color::Green),
                            )
                        })
                        .collect()
                })
                .collect()
        };
        let new = |text: &str| (text.to_string(), false, true);
        let known = |text: &str| (text.to_string(), true, false);
        let label = ("New: ".to_string(), false, false);

        // Nothing approved yet: all of it is new.
        assert_eq!(
            rendered("aws ec2 describe-instances --profile dev | head -3"),
            vec![vec![label.clone(), new("aws --profile dev ec2 describe-instances")]]
        );
        for entry in approval_ledger::approved_entries(
            thread_id,
            &shell("aws ec2 describe-instances --profile dev"),
            "/w",
            /*prefixes*/ None,
            /*network*/ false,
        ) {
            approval_ledger::remember(entry);
        }
        // `aws ec2` is approved for `dev`: for `aws sts` the program and profile are known.
        assert_eq!(
            rendered("sleep 5; aws sts get-caller-identity --profile dev; python3 x.py"),
            vec![
                vec![
                    label.clone(),
                    known("aws --profile dev "),
                    new("sts get-caller-identity")
                ],
                vec![label.clone(), new("python3")],
            ]
        );
        // The same subcommand under another profile: the profile name is the new part,
        // and so is the operation, which was not part of what was approved.
        assert_eq!(
            rendered("aws ec2 describe-instances --profile prod"),
            vec![vec![
                label,
                known("aws --profile "),
                new("prod "),
                known("ec2 "),
                new("describe-instances")
            ]]
        );
        // A harmless-only command has no such line, and neither has a word-for-word one
        // that starts like nothing approved.
        assert_eq!(rendered("ls -la | head"), Vec::<Vec<(String, bool, bool)>>::new());
        assert_eq!(rendered("rm -r tmp"), Vec::<Vec<(String, bool, bool)>>::new());

        // A word-for-word command is compared with the ones approved before it.
        let first = "ssh -o BatchMode=yes -o ConnectTimeout=15 bastion-oregon 'apt-get -s full-upgrade 2>/dev/null | tail -4'";
        for entry in approval_ledger::approved_entries(
            thread_id,
            &shell(first),
            "/w",
            /*prefixes*/ None,
            /*network*/ false,
        ) {
            approval_ledger::remember(entry);
        }
        assert_eq!(
            rendered("ssh -o BatchMode=yes -o ConnectTimeout=15 shalesim-prod-oregon-bastion 'apt-get -s full-upgrade 2>/dev/null | tail -4'"),
            vec![vec![
                ("New: ".to_string(), false, false),
                known("ssh -o BatchMode=yes -o ConnectTimeout=15 "),
                new("shalesim-prod-oregon-bastion "),
                known("'apt-get -s full-upgrade 2>/dev/null | tail -4'"),
            ]]
        );
        // An option that moved is still known.
        assert_eq!(
            rendered("ssh -o ConnectTimeout=15 shalesim-prod-oregon-bastion -o BatchMode=yes 'apt-get -s full-upgrade 2>/dev/null | tail -4'"),
            vec![vec![
                ("New: ".to_string(), false, false),
                known("ssh -o ConnectTimeout=15 "),
                new("shalesim-prod-oregon-bastion "),
                known("-o BatchMode=yes 'apt-get -s full-upgrade 2>/dev/null | tail -4'"),
            ]]
        );
        // The same host, another remote command: the host is known too.
        assert_eq!(
            rendered("ssh -o BatchMode=yes -o ConnectTimeout=15 bastion-oregon 'uptime'"),
            vec![vec![
                ("New: ".to_string(), false, false),
                known("ssh -o BatchMode=yes -o ConnectTimeout=15 bastion-oregon "),
                new("'uptime'"),
            ]]
        );
    }

    #[test]
    fn a_chosen_depth_is_sent_as_prefixes() {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let options = exec_options(
            &[
                "bash".to_string(),
                "-lc".to_string(),
                "aws ssm list-commands --profile dev | sed -n 1p".to_string(),
            ],
            &[CommandExecutionApprovalDecision::AcceptForSession],
            /*network_approval_context*/ None,
            /*additional_permissions*/ None,
            &keymap.approval,
        );
        let prefixes: Vec<Vec<String>> = options
            .iter()
            .filter_map(|option| match &option.decision {
                ApprovalDecision::RememberPrefixes { prefixes } => Some(
                    prefixes.iter().map(|prefix| prefix.join(" ")).collect(),
                ),
                _ => None,
            })
            .collect();
        assert_eq!(
            prefixes,
            vec![
                Vec::<String>::new(),
                vec!["aws --profile dev".to_string(), "sed".to_string()],
                vec!["aws --profile dev ssm".to_string(), "sed".to_string()],
                vec!["aws --profile dev ssm list-commands".to_string(), "sed".to_string()],
            ]
        );
    }

    #[test]
    fn session_option_shows_the_exact_command_when_that_is_what_is_remembered() {
        assert_eq!(
            session_label(&["bash", "-lc", "cargo build && rm -r tmp"]),
            "Yes, and don't ask again for [cargo build && rm -r tmp] in this session"
        );
        assert_eq!(
            session_label(&["bash", "-lc", "rm -fR tmp"]),
            "Yes, and don't ask again for [rm -fR tmp] in this session"
        );
        assert_eq!(
            session_label(&["curl", "-s", "https://example.com"]),
            "Yes, and don't ask again for [curl -s https://example.com] in this session"
        );
        let long = format!("rm -r tmp {}", "--features x ".repeat(8));
        assert_eq!(
            session_label(&["bash", "-lc", &format!("{long} && true")]),
            "Yes, and don't ask again for this exact command in this session"
        );
    }

    #[test]
    fn additional_permissions_exec_options_hide_execpolicy_amendment() {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let additional_permissions = AdditionalPermissionProfile {
            network: None,
            file_system: Some(
                FileSystemPermissions::from_read_write_roots(
                    Some(vec![absolute_path("/tmp/readme.txt")]),
                    Some(vec![absolute_path("/tmp/out.txt")]),
                )
                .into(),
            ),
        };
        let options = exec_options(
            &["curl".to_string()],
            &[
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::Cancel,
            ],
            /*network_approval_context*/ None,
            Some(&additional_permissions),
            &keymap.approval,
        );

        let labels: Vec<String> = options.into_iter().map(|option| option.label).collect();
        assert_eq!(
            labels,
            vec![
                "Yes, proceed".to_string(),
                "No, continue without running it".to_string(),
                "No, and don't ask again for [curl] in this session".to_string(),
                "No, and tell Codex what to do differently".to_string(),
            ]
        );
    }

    #[test]
    fn permissions_options_use_expected_labels() {
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let labels: Vec<String> = permissions_options(&keymap.approval, /*folders*/ None)
            .into_iter()
            .map(|option| option.label)
            .collect();
        assert_eq!(
            labels,
            vec![
                "Yes, grant these permissions for this turn".to_string(),
                "Yes, grant for this turn with strict auto review".to_string(),
                "Yes, grant these permissions for this session".to_string(),
                "No, continue without permissions".to_string(),
            ]
        );
    }

    #[test]
    fn additional_permissions_rule_shows_non_path_file_system_entries() {
        let additional_permissions = AdditionalPermissionProfile {
            network: None,
            file_system: Some(AdditionalFileSystemPermissions {
                read: None,
                write: None,
                entries: Some(vec![
                    FileSystemSandboxEntry {
                        path: FileSystemPath::Special {
                            value: FileSystemSpecialPath::Root,
                        },
                        access: FileSystemAccessMode::Write,
                    },
                    FileSystemSandboxEntry {
                        path: FileSystemPath::GlobPattern {
                            pattern: "**/*.env".to_string(),
                        },
                        access: FileSystemAccessMode::Deny,
                    },
                ]),
                glob_scan_max_depth: None,
            }),
        };

        assert_eq!(
            permission_block_text(&additional_permissions, /*origins*/ None),
            vec![
                "Permissions:",
                "  write:",
                "    :root",
                "  deny read:",
                "    glob **/*.env",
            ]
        );
    }

    #[test]
    fn additional_permissions_rule_uses_workspace_roots_label() {
        let additional_permissions = AdditionalPermissionProfile {
            network: None,
            file_system: Some(AdditionalFileSystemPermissions {
                read: None,
                write: None,
                entries: Some(vec![FileSystemSandboxEntry {
                    path: FileSystemPath::Special {
                        value: FileSystemSpecialPath::ProjectRoots {
                            subpath: Some(LegacyAppPathString::from_path(std::path::Path::new(
                                ".git",
                            ))),
                        },
                    },
                    access: FileSystemAccessMode::Read,
                }]),
                glob_scan_max_depth: None,
            }),
        };

        assert_eq!(
            permission_block_text(&additional_permissions, /*origins*/ None),
            vec!["Permissions:", "  read:", "    :workspace_roots/.git"]
        );
    }

    // boa-codex: the permissions block. Text, order and folding are also covered by
    // `codex_protocol::permission_display` tests, which run without the TUI.
    fn permission_block_text(
        additional_permissions: &AdditionalPermissionProfile,
        origins: Option<&PermissionOrigins>,
    ) -> Vec<String> {
        additional_permissions_lines(additional_permissions, origins)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn path_origin(
        path: &str,
        write: bool,
        origin: PermissionOrigin,
    ) -> FileSystemPermissionOrigin {
        FileSystemPermissionOrigin {
            path: LegacyAppPathString::from_abs_path(&absolute_path(path)),
            write,
            origin,
        }
    }

    fn network_and_files(read: &[&str], write: &[&str]) -> AdditionalPermissionProfile {
        let paths = |paths: &[&str]| Some(paths.iter().map(|path| absolute_path(path)).collect());
        AdditionalPermissionProfile {
            network: Some(AdditionalNetworkPermissions {
                enabled: Some(true),
            }),
            file_system: Some(
                FileSystemPermissions::from_read_write_roots(paths(read), paths(write)).into(),
            ),
        }
    }

    #[test]
    fn permission_block_puts_new_entries_first_and_tags_origins() {
        let permissions = network_and_files(
            &["/Users/x/src/OSDU", "/Users/x/.ssh/config", "/Users/x/.azure"],
            &["/Users/x/src/OSDU/docs_rag"],
        );
        let origins = PermissionOrigins {
            network: Some(PermissionOrigin::ThisCommandOnly),
            file_system: vec![
                path_origin("/Users/x/src/OSDU", false, PermissionOrigin::Session),
                path_origin("/Users/x/.ssh/config", false, PermissionOrigin::ThisCommandOnly),
                path_origin("/Users/x/.azure", false, PermissionOrigin::New),
                path_origin("/Users/x/src/OSDU/docs_rag", true, PermissionOrigin::Default),
            ],
        };

        assert_eq!(
            permission_block_text(&permissions, Some(&origins)),
            vec![
                "Permissions:",
                "  network                       this command only",
                "  read:",
                "    /Users/x/.azure             NEW",
                "    /Users/x/.ssh/config        this command only",
                "    /Users/x/src/OSDU           allowed earlier this session",
                "  write:",
                "    /Users/x/src/OSDU/docs_rag  allowed by default",
            ]
        );
    }

    #[test]
    fn permission_block_styles_new_green_bold_and_allowed_dim() {
        let permissions = network_and_files(&["/Users/x/.azure", "/Users/x/src/OSDU"], &[]);
        let origins = PermissionOrigins {
            network: Some(PermissionOrigin::ThisCommandOnly),
            file_system: vec![
                path_origin("/Users/x/.azure", false, PermissionOrigin::New),
                path_origin("/Users/x/src/OSDU", false, PermissionOrigin::Session),
            ],
        };

        let lines = additional_permissions_lines(&permissions, Some(&origins));

        let accent = crate::style::accent_color();
        // network: accent, with its tag.
        assert_eq!(lines[1].spans[0].style.fg, Some(accent));
        assert_eq!(lines[1].spans[2].content.as_ref(), "this command only");
        // The new entry: green and bold, tag included.
        let new = &lines[3];
        assert_eq!(new.spans[2].content.as_ref(), "NEW");
        for span in [&new.spans[0], &new.spans[2]] {
            assert_eq!(span.style.fg, Some(ratatui::style::Color::Green));
            assert!(
                span.style
                    .add_modifier
                    .contains(ratatui::style::Modifier::BOLD)
            );
        }
        // The session's entry: dimmed.
        let session = &lines[4];
        for span in [&session.spans[0], &session.spans[2]] {
            assert!(
                span.style
                    .add_modifier
                    .contains(ratatui::style::Modifier::DIM)
            );
        }
    }

    #[test]
    fn permission_block_matches_origins_on_access_as_well_as_path() {
        // Reading is allowed already; writing the same folder is what is asked.
        let permissions = AdditionalPermissionProfile {
            network: None,
            file_system: Some(
                FileSystemPermissions::from_read_write_roots(
                    Some(vec![absolute_path("/Users/x/src/OSDU")]),
                    Some(vec![absolute_path("/Users/x/src/OSDU")]),
                )
                .into(),
            ),
        };
        let origins = PermissionOrigins {
            network: None,
            file_system: vec![
                path_origin("/Users/x/src/OSDU", false, PermissionOrigin::Session),
                path_origin("/Users/x/src/OSDU", true, PermissionOrigin::New),
            ],
        };

        assert_eq!(
            permission_block_text(&permissions, Some(&origins)),
            vec![
                "Permissions:",
                "  read:",
                "    /Users/x/src/OSDU  allowed earlier this session",
                "  write:",
                "    /Users/x/src/OSDU  NEW",
            ]
        );
    }

    #[test]
    fn permission_block_without_origins_is_plain_accent() {
        let permissions = network_and_files(&["/tmp/readme.txt"], &["/tmp/out.txt"]);

        let lines = additional_permissions_lines(&permissions, /*origins*/ None);

        assert_eq!(
            permission_block_text(&permissions, /*origins*/ None),
            vec![
                "Permissions:",
                "  network",
                "  read:",
                "    /tmp/readme.txt",
                "  write:",
                "    /tmp/out.txt",
            ]
        );
        let accent = crate::style::accent_color();
        for index in [1, 3, 5] {
            assert_eq!(lines[index].spans.len(), 1);
            assert_eq!(lines[index].spans[0].style.fg, Some(accent));
        }
    }

    #[test]
    fn permission_block_shows_an_entry_the_origins_do_not_name() {
        let permissions = network_and_files(&["/Users/x/.azure", "/Users/x/.aws"], &[]);
        let origins = PermissionOrigins {
            network: Some(PermissionOrigin::ThisCommandOnly),
            file_system: vec![path_origin(
                "/Users/x/.azure",
                false,
                PermissionOrigin::Default,
            )],
        };

        // Nothing says `.aws` is allowed, so it is listed with the new entries, untagged.
        assert_eq!(
            permission_block_text(&permissions, Some(&origins)),
            vec![
                "Permissions:",
                "  network            this command only",
                "  read:",
                "    /Users/x/.aws",
                "    /Users/x/.azure  allowed by default",
            ]
        );
    }

    #[test]
    fn permissions_session_shortcut_submits_session_scope() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(make_permissions_request(), tx, Features::with_defaults());

        view.handle_key_event(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));

        let mut saw_op = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::RequestPermissionsResponse { response, .. },
                ..
            } = ev
            {
                assert_eq!(response.scope, PermissionGrantScope::Session);
                saw_op = true;
                break;
            }
        }
        assert!(
            saw_op,
            "expected permission approval decision to emit a session-scoped response"
        );
    }

    #[test]
    fn permissions_deny_shortcut_uses_deny_keymap() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut keymap = crate::keymap::RuntimeKeymap::defaults();
        keymap.approval.deny = vec![key_hint::plain(KeyCode::Char('x'))];
        keymap.approval.decline = Vec::new();
        let mut view = make_overlay_with_keymap(
            make_permissions_request(),
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));

        let mut saw_op = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::RequestPermissionsResponse { response, .. },
                ..
            } = ev
            {
                assert!(response.permissions.is_empty());
                assert_eq!(response.scope, PermissionGrantScope::Turn);
                assert!(!response.strict_auto_review);
                saw_op = true;
                break;
            }
        }
        assert!(
            saw_op,
            "expected permission deny shortcut to emit an empty permission response"
        );
    }

    #[test]
    fn permissions_strict_auto_review_shortcut_submits_turn_scope_with_strict_review() {
        let (tx, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut view = make_overlay(make_permissions_request(), tx, Features::with_defaults());

        view.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));

        let mut saw_op = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::RequestPermissionsResponse { response, .. },
                ..
            } = ev
            {
                assert_eq!(response.scope, PermissionGrantScope::Turn);
                assert!(response.strict_auto_review);
                saw_op = true;
                break;
            }
        }
        assert!(
            saw_op,
            "expected permission approval decision to emit a strict auto review response"
        );
    }

    #[test]
    fn additional_permissions_prompt_shows_permission_rule_line() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let exec_request = ApprovalRequest::Exec(ExecApprovalRequest {
            kind: Default::default(),
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".into(),
            environment_id: None,
            command: vec!["cat".into(), "/tmp/readme.txt".into()],
            reason: None,
            available_decisions: vec![
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::Cancel,
            ],
            network_approval_context: None,
            permission_origins: None,
            additional_permissions: Some(AdditionalPermissionProfile {
                network: Some(AdditionalNetworkPermissions {
                    enabled: Some(true),
                }),
                file_system: Some(
                    FileSystemPermissions::from_read_write_roots(
                        Some(vec![absolute_path("/tmp/readme.txt")]),
                        Some(vec![absolute_path("/tmp/out.txt")]),
                    )
                    .into(),
                ),
            }),
            cwd: None,
            risk: None,
        });

        let view = make_overlay(exec_request, tx, Features::with_defaults());
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, view.desired_height(/*width*/ 100)));
        view.render(
            Rect::new(0, 0, 100, view.desired_height(/*width*/ 100)),
            &mut buf,
        );

        let rendered: Vec<String> = (0..buf.area.height)
            .map(|row| {
                (0..buf.area.width)
                    .map(|col| buf[(col, row)].symbol().to_string())
                    .collect()
            })
            .collect();

        assert!(
            rendered.iter().any(|line| line.contains("Permissions:")),
            "expected the permissions block, got {rendered:?}"
        );
        assert!(
            rendered.iter().any(|line| line.trim() == "network"),
            "expected network permission text, got {rendered:?}"
        );
    }

    #[test]
    fn additional_permissions_prompt_snapshot() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let exec_request = ApprovalRequest::Exec(ExecApprovalRequest {
            kind: Default::default(),
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".into(),
            environment_id: None,
            command: vec!["cat".into(), "/tmp/readme.txt".into()],
            reason: Some("need filesystem access".into()),
            available_decisions: vec![
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::Cancel,
            ],
            network_approval_context: None,
            permission_origins: None,
            additional_permissions: Some(AdditionalPermissionProfile {
                network: Some(AdditionalNetworkPermissions {
                    enabled: Some(true),
                }),
                file_system: Some(
                    FileSystemPermissions::from_read_write_roots(
                        Some(vec![absolute_path("/tmp/readme.txt")]),
                        Some(vec![absolute_path("/tmp/out.txt")]),
                    )
                    .into(),
                ),
            }),
            cwd: None,
            risk: None,
        });

        let view = make_overlay(exec_request, tx, Features::with_defaults());
        assert_snapshot!(
            "approval_overlay_additional_permissions_prompt",
            normalize_snapshot_paths(render_overlay_lines(&view, /*width*/ 120))
        );
    }

    #[test]
    fn permissions_prompt_snapshot() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let view = make_overlay(make_permissions_request(), tx, Features::with_defaults());
        assert_snapshot!(
            "approval_overlay_permissions_prompt",
            normalize_snapshot_paths(render_overlay_lines(&view, /*width*/ 120))
        );
    }

    // boa-codex: the prompt shows what will run, character for character. A character
    // with no visible form of its own is written as an escape, so a command that reads
    // one way and runs another cannot be shown as an honest-looking line.
    #[test]
    fn exec_prompt_shows_the_characters_a_command_hides() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut request = make_exec_request();
        if let ApprovalRequest::Exec(request) = &mut request {
            request.command = vec![
                "bash".to_string(),
                "-lc".to_string(),
                "cat \u{202e}gpj/notes \u{200b}\r&& echo \x1b[31mred".to_string(),
            ];
            request.reason = Some("read the \u{200b}notes\r first".to_string());
        }
        let view = make_overlay(request, tx, Features::with_defaults());
        let rendered = render_overlay_lines(&view, /*width*/ 120);
        for hidden in ['\u{202e}', '\u{200b}', '\r', '\x1b'] {
            assert!(
                !rendered.contains(hidden),
                "raw {hidden:?} reached the screen: {rendered}"
            );
        }
        assert_snapshot!(
            "approval_overlay_exec_command_with_hidden_characters",
            rendered
        );
    }

    // boa-codex: what "don't ask again" covers is named with the program the command
    // names, directory and all: `./git` is not the `git` in PATH.
    #[test]
    fn exec_prompt_keeps_the_directory_of_a_program_named_by_path() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut request = make_exec_request();
        if let ApprovalRequest::Exec(request) = &mut request {
            request.command = vec![
                "bash".to_string(),
                "-lc".to_string(),
                "./git fetch origin".to_string(),
            ];
            request.reason = Some("not approved for the session yet: ./git fetch".to_string());
        }
        let view = make_overlay(request, tx, Features::with_defaults());
        let rendered = render_overlay_lines(&view, /*width*/ 120);
        assert!(
            rendered.contains("./git fetch"),
            "the prompt dropped the directory: {rendered}"
        );
        assert!(!rendered.contains("[git fetch"));
        assert_snapshot!("approval_overlay_exec_program_named_by_path", rendered);
    }

    // boa-codex: the same for a path the prompt asks access to.
    #[test]
    fn a_path_with_a_character_that_cannot_be_seen_is_shown_as_an_escape() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut request = make_exec_request();
        if let ApprovalRequest::Exec(request) = &mut request {
            request.command = vec!["cat".to_string(), "notes".to_string()];
            request.reason = None;
            request.additional_permissions = Some(AdditionalPermissionProfile {
                network: None,
                file_system: Some(
                    FileSystemPermissions::from_read_write_roots(
                        Some(vec![absolute_path("/tmp/notes\u{200b}.txt")]),
                        /*writes*/ None,
                    )
                    .into(),
                ),
            });
        }
        let view = make_overlay(request, tx, Features::with_defaults());
        let rendered = render_overlay_lines(&view, /*width*/ 120);
        assert!(
            rendered.contains(r"/tmp/notes\u{200b}.txt"),
            "the path was shown without its escape: {rendered}"
        );
        assert!(
            !rendered.contains('\u{200b}'),
            "raw U+200B reached the screen"
        );
    }

    #[test]
    fn apply_patch_prompt_with_thread_label_omits_command_line() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let mut changes = HashMap::new();
        changes.insert(
            PathBuf::from("bug1.txt"),
            FileChange::Add {
                content: "one\ntwo\nthree\n".to_string(),
            },
        );
        changes.insert(
            PathBuf::from("old.txt"),
            FileChange::Update {
                unified_diff: String::new(),
                move_path: Some(PathBuf::from("new.txt")),
            },
        );
        let (foreign_path, foreign_move_path) = (r"C:\workspace\old.txt", r"C:\workspace\new.txt");
        changes.insert(
            PathBuf::from(foreign_path),
            FileChange::Update {
                unified_diff: String::new(),
                move_path: Some(PathBuf::from(foreign_move_path)),
            },
        );
        let request = ApprovalRequest::ApplyPatch(ApplyPatchApprovalRequest {
            thread_id: ThreadId::new(),
            thread_label: Some("Banach [worker]".to_string()),
            id: "test".to_string(),
            reason: None,
            cwd: test_path_buf("/tmp").abs(),
            changes,
            grant_root: None,
        });
        let keymap = crate::keymap::RuntimeKeymap::defaults();
        let view = ApprovalOverlay::new(
            request,
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );
        let rendered = render_overlay_lines(&view, /*width*/ 120);
        assert!(rendered.contains("Thread: Banach [worker]"));
        assert!(rendered.contains("Description: Apply proposed file edits"));
        for path in ["/tmp/bug1.txt", "/tmp/new.txt", "/tmp/old.txt"] {
            assert!(rendered.contains(&format!("Destination: {}", test_path_buf(path).display())));
        }
        for path in [foreign_path, foreign_move_path] {
            assert!(rendered.contains(&format!("Destination: {path}")));
        }
        assert!(rendered.contains("o to open thread"));
        assert!(!rendered.contains("$ apply_patch"));
    }

    #[test]
    fn apply_patch_prompt_without_changes_shows_unavailable_destination() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let request = ApprovalRequest::ApplyPatch(ApplyPatchApprovalRequest {
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".to_string(),
            reason: None,
            cwd: absolute_path("/tmp"),
            changes: HashMap::new(),
            grant_root: None,
        });
        let view = make_overlay(request, tx, Features::with_defaults());
        assert_snapshot!(
            "approval_overlay_patch_destination_unavailable",
            normalize_snapshot_paths(render_overlay_lines(&view, /*width*/ 120))
        );
    }

    #[test]
    fn apply_patch_prompt_names_the_folder_the_patch_opens() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let request = ApprovalRequest::ApplyPatch(ApplyPatchApprovalRequest {
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".to_string(),
            reason: None,
            cwd: absolute_path("/tmp"),
            changes: HashMap::new(),
            grant_root: Some(PathBuf::from("/home/user/notes")),
        });
        let view = make_overlay(request, tx, Features::with_defaults());
        let rendered = render_overlay_lines(&view, /*width*/ 120);
        // The folder is wider than the diff, so the prompt has to say it out loud.
        assert!(rendered.contains("write:"), "{rendered}");
        assert!(rendered.contains("/home/user/notes"), "{rendered}");
        assert!(rendered.contains("NEW"), "{rendered}");
    }

    #[test]
    fn network_exec_prompt_title_includes_host() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx);
        let exec_request = ApprovalRequest::Exec(ExecApprovalRequest {
            kind: Default::default(),
            thread_id: ThreadId::new(),
            thread_label: None,
            id: "test".into(),
            environment_id: None,
            command: vec!["curl".into(), "https://example.com".into()],
            reason: Some("network request blocked".into()),
            available_decisions: vec![
                CommandExecutionApprovalDecision::Accept,
                CommandExecutionApprovalDecision::AcceptForSession,
                CommandExecutionApprovalDecision::ApplyNetworkPolicyAmendment {
                    network_policy_amendment: NetworkPolicyAmendment {
                        host: "example.com".to_string(),
                        action: NetworkPolicyRuleAction::Allow,
                    },
                },
                CommandExecutionApprovalDecision::Cancel,
            ],
            network_approval_context: Some(NetworkApprovalContext {
                host: "example.com".to_string(),
                protocol: NetworkApprovalProtocol::Https,
            }),
            permission_origins: None,
            additional_permissions: None,
            cwd: None,
            risk: None,
        });

        let view = make_overlay(exec_request, tx, Features::with_defaults());
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, view.desired_height(/*width*/ 100)));
        view.render(
            Rect::new(0, 0, 100, view.desired_height(/*width*/ 100)),
            &mut buf,
        );
        assert_snapshot!("network_exec_prompt", format!("{buf:?}"));

        let rendered: Vec<String> = (0..buf.area.height)
            .map(|row| {
                (0..buf.area.width)
                    .map(|col| buf[(col, row)].symbol().to_string())
                    .collect()
            })
            .collect();

        assert!(
            rendered.iter().any(|line| {
                line.contains("Do you want to approve network access to \"example.com\"?")
            }),
            "expected network title to include host, got {rendered:?}"
        );
        assert!(
            !rendered.iter().any(|line| line.contains("$ curl")),
            "network prompt should not show command line, got {rendered:?}"
        );
        assert!(
            !rendered.iter().any(|line| line.contains("don't ask again")),
            "network prompt should not show execpolicy option, got {rendered:?}"
        );
    }

    #[test]
    fn ctrl_shift_a_opens_fullscreen() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut view = make_overlay(make_exec_request(), tx, Features::with_defaults());

        view.handle_key_event(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));

        let mut saw_fullscreen = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, AppEvent::FullScreenApprovalRequest(_)) {
                saw_fullscreen = true;
                break;
            }
        }
        assert!(saw_fullscreen, "expected ctrl+shift+a to open fullscreen");
    }

    #[test]
    fn exec_history_cell_wraps_with_two_space_indent() {
        let command = vec![
            "/bin/zsh".into(),
            "-lc".into(),
            "git add tui/src/render/mod.rs tui/src/render/renderable.rs".into(),
        ];
        let cell = history_cell::new_approval_decision_cell(
            history_cell::ApprovalDecisionSubject::Command(command),
            ReviewDecision::Approved,
            history_cell::ApprovalDecisionActor::User,
        );
        let lines = cell.display_lines(/*width*/ 28);
        let rendered: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        let expected = vec![
            "✔ You approved codex to run".to_string(),
            "  git add tui/src/render/".to_string(),
            "  mod.rs tui/src/render/".to_string(),
            "  renderable.rs this time".to_string(),
        ];
        assert_eq!(rendered, expected);
    }

    #[test]
    fn exec_history_cell_does_not_render_blank_action_for_empty_command() {
        let approved = history_cell::new_approval_decision_cell(
            history_cell::ApprovalDecisionSubject::Command(Vec::new()),
            ReviewDecision::Approved,
            history_cell::ApprovalDecisionActor::User,
        );
        assert_eq!(
            render_history_cell_lines(approved.as_ref(), /*width*/ 80),
            vec!["✔ You approved this request this time".to_string()]
        );

        let approved_for_session = history_cell::new_approval_decision_cell(
            history_cell::ApprovalDecisionSubject::Command(Vec::new()),
            ReviewDecision::ApprovedForSession,
            history_cell::ApprovalDecisionActor::User,
        );
        assert_eq!(
            render_history_cell_lines(approved_for_session.as_ref(), /*width*/ 80),
            vec!["✔ You approved this request every time this session".to_string()]
        );
    }

    #[test]
    fn network_access_command_history_uses_target_without_structured_context() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut view = make_overlay(
            ApprovalRequest::Exec(ExecApprovalRequest {
                kind: Default::default(),
                thread_id: ThreadId::new(),
                thread_label: None,
                id: "test".into(),
                environment_id: None,
                command: vec![
                    "network-access".to_string(),
                    "https://example.com:8443".to_string(),
                ],
                reason: None,
                available_decisions: vec![
                    CommandExecutionApprovalDecision::Accept,
                    CommandExecutionApprovalDecision::Cancel,
                ],
                network_approval_context: None,
                permission_origins: None,
                additional_permissions: None,
                cwd: None,
                risk: None,
            }),
            tx,
            Features::with_defaults(),
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

        let mut decision = None;
        while let Ok(event) = rx.try_recv() {
            if let AppEvent::InsertHistoryCell(cell) = event {
                decision = Some(cell);
                break;
            }
        }
        let decision = decision.expect("expected decision cell in history");
        assert_eq!(
            render_history_cell_lines(decision.as_ref(), /*width*/ 80),
            vec![
                "✔ You approved codex network access to https://example.com:8443 this time"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn esc_cancels_mcp_elicitation() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut view = make_overlay(make_elicitation_request(), tx, Features::with_defaults());

        view.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        let mut decision = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ResolveElicitation { decision: d, .. },
                ..
            } = ev
            {
                decision = Some(d);
                break;
            }
        }
        assert_eq!(decision, Some(McpServerElicitationAction::Cancel));
    }

    #[test]
    fn esc_still_cancels_elicitation_with_custom_overlap() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut keymap = crate::keymap::RuntimeKeymap::defaults();
        keymap.approval.decline = vec![
            key_hint::plain(KeyCode::Esc),
            key_hint::plain(KeyCode::Char('n')),
        ];
        keymap.approval.cancel = vec![key_hint::plain(KeyCode::Char('x'))];

        let mut view = make_overlay_with_keymap(
            make_elicitation_request(),
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );

        view.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let mut esc_decision = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ResolveElicitation { decision, .. },
                ..
            } = ev
            {
                esc_decision = Some(decision);
                break;
            }
        }
        assert_eq!(esc_decision, Some(McpServerElicitationAction::Cancel));

        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut keymap = crate::keymap::RuntimeKeymap::defaults();
        keymap.approval.decline = vec![
            key_hint::plain(KeyCode::Esc),
            key_hint::plain(KeyCode::Char('n')),
        ];
        keymap.approval.cancel = vec![key_hint::plain(KeyCode::Char('x'))];

        let mut view = make_overlay_with_keymap(
            make_elicitation_request(),
            tx,
            Features::with_defaults(),
            keymap.approval,
            keymap.list,
        );
        view.handle_key_event(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        let mut n_decision = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ResolveElicitation { decision, .. },
                ..
            } = ev
            {
                n_decision = Some(decision);
                break;
            }
        }
        assert_eq!(n_decision, Some(McpServerElicitationAction::Decline));
    }

    #[test]
    fn enter_sets_last_selected_index_without_dismissing() {
        let (tx_raw, mut rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let mut view = make_overlay(make_exec_request(), tx, Features::with_defaults());
        view.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(
            view.is_complete(),
            "exec approval should complete without queued requests"
        );

        let mut decision = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::SubmitThreadOp {
                op: Op::ExecApproval { decision: d, .. },
                ..
            } = ev
            {
                decision = Some(d);
                break;
            }
        }
        assert_eq!(decision, Some(CommandExecutionApprovalDecision::Accept));
    }

    // boa-codex (classifier): the assessment, when the server sends one, is one line between the
    // command and the answers; when it does not, the prompt is the prompt it always was.
    fn exec_request_with_risk(command: &[&str], risk: Option<RiskAssessment>) -> ApprovalRequest {
        let mut request = make_exec_request();
        if let ApprovalRequest::Exec(request) = &mut request {
            request.command = command.iter().map(|arg| (*arg).to_string()).collect();
            request.reason = None;
            request.risk = risk;
        }
        request
    }

    fn risk(level: RiskLevel, reasons: &[&str], summary: Option<&str>) -> RiskAssessment {
        RiskAssessment {
            level,
            reasons: reasons.iter().map(|reason| (*reason).to_string()).collect(),
            summary: summary.map(str::to_string),
        }
    }

    /// What the prompt paints in `width` by `height`, one entry per row, with the OSC 8 bytes
    /// a hyperlinked cell carries next to its text taken back out again.
    fn overlay_rows(view: &ApprovalOverlay, width: u16, height: u16) -> Vec<String> {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        view.render(Rect::new(0, 0, width, height), &mut buf);
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|col| crate::terminal_hyperlinks::strip_osc8(buf[(col, row)].symbol()))
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    /// The whole prompt, as tall as it wants to be.
    fn overlay_at(view: &ApprovalOverlay, width: u16) -> Vec<String> {
        overlay_rows(view, width, view.desired_height(width))
    }

    /// The classifier rows, without the two columns of indentation the prompt adds, and
    /// failing when there is not exactly one of them.
    fn classifier_rows(rows: &[String]) -> Vec<String> {
        let rows = rows
            .iter()
            .map(|row| row.trim_start().to_string())
            .filter(|row| row.starts_with("classifier: "))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "exactly one line, never wrapped:\n{rows:#?}");
        rows
    }

    #[test]
    fn classifier_line_shows_one_line_per_level() {
        let mut snapshots = Vec::new();
        for (level, command, reasons) in [
            (
                RiskLevel::Green,
                vec!["cat", "README.md"],
                vec!["clean", "no outbound data", "no large requests"],
            ),
            (
                RiskLevel::Yellow,
                vec!["flyctl", "apps", "status", "--json"],
                vec![
                    "unknown tool flyctl",
                    "a computed value names the host",
                    "read-only fetch from api.fly.dev",
                ],
            ),
            (
                RiskLevel::Orange,
                vec!["sed", "-i", "s/old/new/", "README.md"],
                vec![
                    "overwrites tracked README.md",
                    "a file it did not create",
                    "no outbound data",
                ],
            ),
            (
                RiskLevel::Red,
                vec![
                    "curl",
                    "-d",
                    "@payload.json",
                    "https://api.example.com/v1/import",
                ],
                vec![
                    "sends 3.4 KB from payload.json to api.example.com",
                    "carries a credential in the URL",
                    "writes ./out/response.json",
                ],
            ),
        ] {
            let (tx, _rx) = unbounded_channel::<AppEvent>();
            let view = make_overlay(
                exec_request_with_risk(
                    &command,
                    Some(risk(
                        level,
                        &reasons,
                        Some("Sends payload.json to the api."),
                    )),
                ),
                AppEventSender::new(tx),
                Features::with_defaults(),
            );
            let rows = overlay_at(&view, /*width*/ 60);
            let shown = rows.join("\n");
            let line = classifier_rows(&rows).remove(0);
            assert!(
                line.starts_with(&format!("classifier: [{}]", level.verdict())),
                "{line:?}"
            );
            assert!(
                line.chars().count() <= 60,
                "wider than the terminal: {line:?}"
            );
            assert!(
                shown.contains("classifier:")
                    && shown.find("$ ") < shown.find("classifier:")
                    && shown.find("classifier:") < shown.find("1. "),
                "the line has to come below the command, right above the answers:\n{shown}"
            );
            // The longer summary goes to clients, never onto this line.
            assert!(
                !shown.contains("Sends payload.json to the api."),
                "the summary was shown:\n{shown}"
            );
            snapshots.push(format!("{level:?} at 60 columns\n{shown}"));
        }
        assert_snapshot!(
            "approval_overlay_classifier_line_each_level",
            snapshots.join("\n\n")
        );
    }

    // A long verdict line is cut at the end, so it stays on one row and cannot push the
    // answers off the screen, however short the terminal is.
    #[test]
    fn classifier_line_stays_on_one_row_and_keeps_the_answers() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let view = make_overlay(
            exec_request_with_risk(
                &[
                    "curl",
                    "-d",
                    "@payload.json",
                    "https://api.example.com/v1/import",
                ],
                Some(risk(
                    RiskLevel::Red,
                    &[
                        "sends 3.4 KB from payload.json to api.example.com",
                        "carries a credential in the URL",
                        "writes ./out/response.json",
                    ],
                    /*summary*/ None,
                )),
            ),
            AppEventSender::new(tx),
            Features::with_defaults(),
        );
        // One row at any width, cut at the end with the verdict whole and first.
        for width in [40, 60] {
            let rows = overlay_at(&view, width);
            let line = classifier_rows(&rows).remove(0);
            assert!(line.starts_with("classifier: [NO] "), "{line:?}");
            assert!(line.ends_with("..."), "not cut at {width}: {line:?}");
            assert!(line.chars().count() <= usize::from(width), "{line:?}");
        }
        // It cannot push the answers away, however short the prompt is.
        for width in [40, 60] {
            for height in 7..=14 {
                let joined = overlay_rows(&view, width, height).join("\n");
                assert!(
                    joined.contains("Yes, proceed") && joined.contains("cancel"),
                    "the answers went off the screen at {width}x{height}:\n{joined}"
                );
            }
        }
    }

    // The line quotes URLs and file names out of the command, so it is escaped the same way
    // the command is; the summary that comes with it is not shown at all.
    #[test]
    fn classifier_line_escapes_a_url_it_cannot_trust() {
        let hidden_url = "https://ex\u{202e}ample.com/notes.txt";
        let reason = format!("reads {hidden_url}");
        let summary = format!("Downloads {hidden_url} into ./notes.txt");
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let view = make_overlay(
            exec_request_with_risk(
                &["curl", hidden_url],
                Some(risk(
                    RiskLevel::Yellow,
                    &[reason.as_str()],
                    Some(summary.as_str()),
                )),
            ),
            AppEventSender::new(tx),
            Features::with_defaults(),
        );
        let rows = overlay_at(&view, /*width*/ 80);
        let rendered = rows.join("\n");
        assert!(
            !rendered.contains('\u{202e}'),
            "raw U+202E reached the screen:\n{rendered}"
        );
        assert!(
            rendered.contains(r"reads https://ex\u{202e}ample.com/notes.txt"),
            "the URL is not escaped:\n{rendered}"
        );
        assert!(
            !rendered.contains("Downloads"),
            "the summary was shown:\n{rendered}"
        );
        assert!(classifier_rows(&rows).remove(0).chars().count() <= 80);
        assert_snapshot!("approval_overlay_classifier_line_escaped_url", rendered);
    }

    // No assessment, nothing extra: an older core gets the prompt it has always had.
    #[test]
    fn no_assessment_shows_no_classifier_line() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let view = make_overlay(
            exec_request_with_risk(&["cat", "README.md"], /*risk*/ None),
            AppEventSender::new(tx),
            Features::with_defaults(),
        );
        let rendered = render_overlay_lines(&view, /*width*/ 60);
        assert!(!rendered.contains("classifier:"), "{rendered}");
        assert_snapshot!("approval_overlay_without_assessment", rendered);
    }

    // A snapshot keeps the glyphs, not the paint, so the line's own colours are checked here, on
    // the cells the prompt actually painted: a dim label, the verdict in its level's colour, and
    // the reasons in the normal text colour.
    #[test]
    fn classifier_line_is_painted_in_its_level_colour() {
        let (tx, _rx) = unbounded_channel::<AppEvent>();
        let view = make_overlay(
            exec_request_with_risk(
                &[
                    "curl",
                    "-d",
                    "@payload.json",
                    "https://api.example.com/imports",
                ],
                Some(risk(
                    RiskLevel::Red,
                    &["sends 3.4 KB from payload.json", "to api.example.com"],
                    /*summary*/ None,
                )),
            ),
            AppEventSender::new(tx),
            Features::with_defaults(),
        );
        let width = 60;
        let height = view.desired_height(width);
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        view.render(Rect::new(0, 0, width, height), &mut buf);
        let row = (0..height)
            .find(|row| {
                (0..width)
                    .map(|col| buf[(col, *row)].symbol())
                    .collect::<String>()
                    .trim_start()
                    .starts_with("classifier: ")
            })
            .expect("the classifier row");
        let text: String = (0..width)
            .map(|col| buf[(col, row)].symbol().to_string())
            .collect();
        let cell = |column: usize| buf[(column as u16, row)].style();
        let indent = text.len() - text.trim_start().len();

        let label = cell(indent);
        assert!(
            label.add_modifier.contains(Modifier::DIM),
            "the label is dim, a style the command block never uses: {label:?}"
        );
        let badge = indent + "classifier: ".len();
        assert_eq!(&text[badge..badge + "[NO]".len()], "[NO]");
        assert_eq!(cell(badge).fg, Some(Color::Red), "the verdict colour");
        assert!(
            cell(badge).add_modifier.contains(Modifier::BOLD),
            "the verdict stands out"
        );
        let last = text.trim_end().len() - 1;
        let reasons = cell(last);
        assert!(
            matches!(reasons.fg, None | Some(Color::Reset)),
            "the reasons are in the normal text colour: {reasons:?}"
        );
        assert!(
            reasons.add_modifier.is_empty() && reasons.sub_modifier.is_empty(),
            "the reasons carry no style of their own: {reasons:?}"
        );
    }
}

#[cfg(test)]
#[path = "approval_overlay/clipping_tests.rs"]
mod clipping_tests;
