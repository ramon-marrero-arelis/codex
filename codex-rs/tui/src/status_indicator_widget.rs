//! Hierarchical thinking display shown while a task is running.

use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use codex_core::config::types::ThinkingDisplayConfig;
use codex_core::config::types::ThinkingDisplayKeyboardHintPosition;
use codex_core::config::types::ThinkingDisplayMode;
use codex_core::config::types::ThinkingDisplayProgressStyle;
use codex_core::config::types::ThinkingDisplaySpinnerStyle;
use codex_core::config::types::ThinkingDisplayTiers;
use codex_protocol::parse_command::ParsedCommand;
use codex_protocol::plan_tool::PlanItemArg;
use codex_protocol::plan_tool::StepStatus;
use codex_protocol::plan_tool::UpdatePlanArgs;
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::text::Text;
use ratatui::widgets::Paragraph;
use ratatui::widgets::WidgetRef;
use unicode_width::UnicodeWidthStr;

use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::diff_render::display_path_for;
use crate::exec_cell::spinner;
use crate::key_hint;
use crate::render::line_utils::prefix_lines;
use crate::render::renderable::Renderable;
use crate::terminal_palette::XTERM_COLORS;
use crate::terminal_palette::best_color;
use crate::text_formatting::capitalize_first;
use crate::text_formatting::truncate_text;
use crate::tui::FrameRequester;

const MISSION_MAX_GRAPHEMES: usize = 60;
const MAX_SUBTASKS: usize = 6;
const PROGRESS_BAR_MIN_WIDTH: usize = 10;
const PROGRESS_ACTIVE_FRACTION: f32 = 0.4;

const STATUS_ICON_PENDING: &str = "○";
const STATUS_ICON_ACTIVE: &str = "▶";
const STATUS_ICON_COMPLETE: &str = "✓";
const STATUS_ICON_FAILED: &str = "✗";
const STATUS_ICON_PAUSED: &str = "⏸";
const STATUS_ICON_RETRYING: &str = "↻";
const STATUS_ICON_SKIPPED: &str = "⊘";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubtaskStatus {
    Pending,
    Active,
    Complete,
    Failed,
    Paused,
    Retrying,
    Skipped,
}

#[derive(Clone, Debug)]
struct Subtask {
    id: String,
    label: String,
    status: SubtaskStatus,
}

#[derive(Clone, Debug)]
struct ThinkingDisplaySnapshot {
    header: String,
    details: Option<String>,
    mission: Option<String>,
    plan_explanation: Option<String>,
    plan: Vec<PlanItemArg>,
    subtasks: Vec<Subtask>,
    reasoning_full: String,
    reasoning_pending: String,
    reasoning_buffered: String,
    reasoning_finalized: bool,
    decision_detected: bool,
    low_confidence_detected: bool,
    last_error_at: Option<Instant>,
    last_progress_at: Instant,
    last_reasoning_stream_at: Instant,
    last_announced_phase: Option<String>,
    last_announced_progress_bucket: Option<u8>,
    display_mode: ThinkingDisplayMode,
    tier_visibility: ThinkingDisplayTiers,
}

#[derive(Clone, Copy)]
struct ThinkingDisplayPalette {
    active: Style,
    complete: Style,
    error: Style,
    warning: Style,
    muted: Style,
}

pub(crate) struct StatusIndicatorWidget {
    config: ThinkingDisplayConfig,
    palette: ThinkingDisplayPalette,
    cwd: PathBuf,

    header: String,
    details: Option<String>,
    mission: Option<String>,
    plan_explanation: Option<String>,
    plan: Vec<PlanItemArg>,
    subtasks: Vec<Subtask>,
    reasoning_full: String,
    reasoning_pending: String,
    reasoning_buffered: String,
    reasoning_finalized: bool,
    decision_detected: bool,
    low_confidence_detected: bool,
    last_error_at: Option<Instant>,
    last_progress_at: Instant,
    last_reasoning_stream_at: Instant,
    last_announced_phase: Option<String>,
    last_announced_progress_bucket: Option<u8>,
    display_mode: ThinkingDisplayMode,
    tier_visibility: ThinkingDisplayTiers,
    streaming_paused: bool,
    paused_snapshot: Option<ThinkingDisplaySnapshot>,

    show_interrupt_hint: bool,
    elapsed_running: Duration,
    last_resume_at: Instant,
    is_paused: bool,
    app_event_tx: AppEventSender,
    frame_requester: FrameRequester,
}

// Format elapsed seconds into a compact human-friendly form used by the status line.
// Examples: 0s, 59s, 1m 00s, 59m 59s, 1h 00m 00s, 2h 03m 09s
pub fn fmt_elapsed_compact(elapsed_secs: u64) -> String {
    if elapsed_secs < 60 {
        return format!("{elapsed_secs}s");
    }
    if elapsed_secs < 3600 {
        let minutes = elapsed_secs / 60;
        let seconds = elapsed_secs % 60;
        return format!("{minutes}m {seconds:02}s");
    }
    let hours = elapsed_secs / 3600;
    let minutes = (elapsed_secs % 3600) / 60;
    let seconds = elapsed_secs % 60;
    format!("{hours}h {minutes:02}m {seconds:02}s")
}

impl StatusIndicatorWidget {
    pub(crate) fn new(
        app_event_tx: AppEventSender,
        frame_requester: FrameRequester,
        config: ThinkingDisplayConfig,
        cwd: PathBuf,
    ) -> Self {
        let palette = palette_from_config(&config);
        let default_mode = config.default_mode;
        let tier_visibility = if config.tiers == ThinkingDisplayTiers::default() {
            tiers_for_mode(default_mode)
        } else {
            config.tiers.clone()
        };
        let now = Instant::now();
        Self {
            config,
            palette,
            cwd,
            header: String::from("Working"),
            details: None,
            mission: None,
            plan_explanation: None,
            plan: Vec::new(),
            subtasks: Vec::new(),
            reasoning_full: String::new(),
            reasoning_pending: String::new(),
            reasoning_buffered: String::new(),
            reasoning_finalized: false,
            decision_detected: false,
            low_confidence_detected: false,
            last_error_at: None,
            last_progress_at: now,
            last_reasoning_stream_at: now,
            last_announced_phase: None,
            last_announced_progress_bucket: None,
            display_mode: default_mode,
            tier_visibility,
            streaming_paused: false,
            paused_snapshot: None,
            show_interrupt_hint: true,
            elapsed_running: Duration::ZERO,
            last_resume_at: now,
            is_paused: false,
            app_event_tx,
            frame_requester,
        }
    }

    /// Update the animated header label (left of the brackets).
    pub(crate) fn update_header(&mut self, header: String) {
        if header.is_empty() {
            return;
        }
        self.header = header;
        self.record_progress();
    }

    /// Update the details text shown below the header.
    pub(crate) fn update_details(&mut self, details: Option<String>) {
        self.details = details
            .filter(|details| !details.trim().is_empty())
            .map(|details| capitalize_first(details.trim_start()));
        if self.details.is_some() {
            self.record_progress();
        }
    }

    pub(crate) fn set_mission(&mut self, mission: String) {
        let normalized = normalize_whitespace(&mission);
        if normalized.is_empty() {
            return;
        }
        self.mission = Some(truncate_text(&normalized, MISSION_MAX_GRAPHEMES));
        self.record_progress();
    }

    pub(crate) fn reset_for_new_task(&mut self) {
        self.header = String::from("Working");
        self.details = None;
        self.mission = None;
        self.plan_explanation = None;
        self.plan.clear();
        self.subtasks.clear();
        self.reasoning_full.clear();
        self.reasoning_pending.clear();
        self.reasoning_buffered.clear();
        self.reasoning_finalized = false;
        self.decision_detected = false;
        self.low_confidence_detected = false;
        self.last_error_at = None;
        self.last_progress_at = Instant::now();
        self.last_reasoning_stream_at = Instant::now();
        self.last_announced_phase = None;
        self.last_announced_progress_bucket = None;
        self.streaming_paused = false;
        self.paused_snapshot = None;
        self.reset_timer();
    }

    pub(crate) fn update_plan(&mut self, update: UpdatePlanArgs, announce: bool) {
        let UpdatePlanArgs { explanation, plan } = update;
        self.plan_explanation = explanation
            .as_ref()
            .map(|text| text.trim())
            .filter(|text| !text.is_empty())
            .map(ToString::to_string);
        self.plan = plan;
        self.record_progress();
        if announce {
            self.maybe_announce_phase_change();
            self.maybe_announce_progress();
        }
    }

    pub(crate) fn update_reasoning_delta(&mut self, delta: String) {
        if delta.is_empty() {
            return;
        }
        let now = Instant::now();
        self.queue_reasoning_delta(&delta, now);
        self.detect_reasoning_signals(&delta);
        self.record_progress();
    }

    pub(crate) fn on_reasoning_section_break(&mut self) {
        self.flush_reasoning_buffer();
        if !self.reasoning_pending.is_empty() {
            self.reasoning_full.push_str(&self.reasoning_pending);
            self.reasoning_full.push_str("\n\n");
            self.reasoning_pending.clear();
        }
    }

    pub(crate) fn on_reasoning_final(&mut self) {
        self.flush_reasoning_buffer();
        if !self.reasoning_pending.is_empty() {
            self.reasoning_full.push_str(&self.reasoning_pending);
            self.reasoning_pending.clear();
        }
        self.reasoning_finalized = true;
    }

    pub(crate) fn on_exec_begin(
        &mut self,
        call_id: String,
        command: &[String],
        parsed: &[ParsedCommand],
    ) {
        let labels = if parsed.is_empty() {
            vec![format!("Run {}", command.join(" "))]
        } else {
            parsed
                .iter()
                .map(|parsed| match parsed {
                    ParsedCommand::Read { path, .. } => {
                        format!("Read {}", display_path_for(path, &self.cwd))
                    }
                    ParsedCommand::ListFiles { path, .. } => match path.as_ref() {
                        Some(path) if !path.is_empty() => {
                            format!("List files in {path}")
                        }
                        _ => "List files".to_string(),
                    },
                    ParsedCommand::Search { query, path, .. } => {
                        let query = query.as_deref().unwrap_or("").trim();
                        let path = path.as_deref().unwrap_or("").trim();
                        match (query.is_empty(), path.is_empty()) {
                            (false, false) => format!("Search \"{query}\" in {path}"),
                            (false, true) => format!("Search \"{query}\""),
                            (true, false) => format!("Search in {path}"),
                            (true, true) => "Search".to_string(),
                        }
                    }
                    ParsedCommand::Unknown { cmd } => format!("Run {cmd}"),
                })
                .collect::<Vec<_>>()
        };

        for (idx, label) in labels.into_iter().enumerate() {
            self.push_subtask(Subtask {
                id: format!("exec:{call_id}:{idx}"),
                label,
                status: SubtaskStatus::Active,
            });
        }
        self.record_progress();
    }

    pub(crate) fn on_exec_end(&mut self, call_id: &str, success: bool) {
        self.update_subtasks_for_prefix(
            &format!("exec:{call_id}:"),
            if success {
                SubtaskStatus::Complete
            } else {
                SubtaskStatus::Failed
            },
        );
        self.record_progress();
    }

    pub(crate) fn on_patch_apply_begin(&mut self, call_id: String, files: usize) {
        let label = if files == 1 {
            "Apply patch (1 file)".to_string()
        } else {
            format!("Apply patch ({files} files)")
        };
        self.push_subtask(Subtask {
            id: format!("patch:{call_id}"),
            label,
            status: SubtaskStatus::Active,
        });
        self.record_progress();
    }

    pub(crate) fn on_patch_apply_end(&mut self, call_id: &str, success: bool) {
        self.update_subtask(
            &format!("patch:{call_id}"),
            if success {
                SubtaskStatus::Complete
            } else {
                SubtaskStatus::Failed
            },
        );
        self.record_progress();
    }

    pub(crate) fn on_web_search_begin(&mut self, call_id: String) {
        self.push_subtask(Subtask {
            id: format!("search:{call_id}"),
            label: "Web search".to_string(),
            status: SubtaskStatus::Active,
        });
        self.record_progress();
    }

    pub(crate) fn on_web_search_end(&mut self, call_id: &str, query: &str) {
        if !query.trim().is_empty() {
            self.update_subtask_label(&format!("search:{call_id}"), format!("Web search: {query}"));
        }
        self.update_subtask(&format!("search:{call_id}"), SubtaskStatus::Complete);
        self.record_progress();
    }

    pub(crate) fn on_mcp_tool_begin(&mut self, call_id: String, label: String) {
        self.push_subtask(Subtask {
            id: format!("mcp:{call_id}"),
            label,
            status: SubtaskStatus::Active,
        });
        self.record_progress();
    }

    pub(crate) fn on_mcp_tool_end(&mut self, call_id: &str, success: bool) {
        self.update_subtask(
            &format!("mcp:{call_id}"),
            if success {
                SubtaskStatus::Complete
            } else {
                SubtaskStatus::Failed
            },
        );
        self.record_progress();
    }

    pub(crate) fn on_view_image(&mut self, path: PathBuf) {
        self.push_subtask(Subtask {
            id: format!("view-image:{}", path.display()),
            label: format!("View image {}", display_path_for(&path, &self.cwd)),
            status: SubtaskStatus::Complete,
        });
        self.record_progress();
    }

    pub(crate) fn note_error(&mut self) {
        self.last_error_at = Some(Instant::now());
        self.record_progress();
    }

    #[cfg(test)]
    pub(crate) fn header(&self) -> &str {
        &self.header
    }

    #[cfg(test)]
    pub(crate) fn details(&self) -> Option<&str> {
        self.details.as_deref()
    }

    pub(crate) fn set_interrupt_hint_visible(&mut self, visible: bool) {
        self.show_interrupt_hint = visible;
    }

    #[cfg(test)]
    pub(crate) fn interrupt_hint_visible(&self) -> bool {
        self.show_interrupt_hint
    }

    pub(crate) fn pause_timer(&mut self) {
        self.pause_timer_at(Instant::now());
    }

    pub(crate) fn resume_timer(&mut self) {
        self.resume_timer_at(Instant::now());
    }

    pub(crate) fn pause_timer_at(&mut self, now: Instant) {
        if self.is_paused {
            return;
        }
        self.elapsed_running += now.saturating_duration_since(self.last_resume_at);
        self.is_paused = true;
    }

    pub(crate) fn resume_timer_at(&mut self, now: Instant) {
        if !self.is_paused {
            return;
        }
        self.last_resume_at = now;
        self.is_paused = false;
        self.frame_requester.schedule_frame();
    }

    fn reset_timer(&mut self) {
        let now = Instant::now();
        self.elapsed_running = Duration::ZERO;
        self.last_resume_at = now;
        self.is_paused = false;
    }

    fn elapsed_duration_at(&self, now: Instant) -> Duration {
        let mut elapsed = self.elapsed_running;
        if !self.is_paused {
            elapsed += now.saturating_duration_since(self.last_resume_at);
        }
        elapsed
    }

    fn elapsed_seconds_at(&self, now: Instant) -> u64 {
        self.elapsed_duration_at(now).as_secs()
    }

    pub fn elapsed_seconds(&self) -> u64 {
        self.elapsed_seconds_at(Instant::now())
    }

    pub(crate) fn toggle_streaming_pause(&mut self) -> bool {
        let next = !self.streaming_paused;
        self.set_streaming_paused(next);
        next
    }

    pub(crate) fn set_streaming_paused(&mut self, paused: bool) {
        if paused == self.streaming_paused {
            return;
        }
        self.streaming_paused = paused;
        self.paused_snapshot = if paused { Some(self.snapshot()) } else { None };
    }

    pub(crate) fn toggle_tier_visibility(&mut self, tier: usize) {
        match tier {
            1 => self.tier_visibility.tier1_visible = !self.tier_visibility.tier1_visible,
            2 => self.tier_visibility.tier2_visible = !self.tier_visibility.tier2_visible,
            3 => self.tier_visibility.tier3_visible = !self.tier_visibility.tier3_visible,
            4 => self.tier_visibility.tier4_visible = !self.tier_visibility.tier4_visible,
            _ => {}
        }
    }

    pub(crate) fn cycle_mode(&mut self) -> ThinkingDisplayMode {
        self.display_mode = match self.display_mode {
            ThinkingDisplayMode::Minimal => ThinkingDisplayMode::Standard,
            ThinkingDisplayMode::Standard => ThinkingDisplayMode::Verbose,
            ThinkingDisplayMode::Verbose => ThinkingDisplayMode::Zen,
            ThinkingDisplayMode::Zen => ThinkingDisplayMode::Minimal,
        };
        self.apply_mode_defaults();
        self.display_mode
    }

    pub(crate) fn set_mode(&mut self, mode: ThinkingDisplayMode) {
        self.display_mode = mode;
        self.apply_mode_defaults();
    }

    pub(crate) fn display_mode(&self) -> ThinkingDisplayMode {
        self.display_mode
    }

    fn apply_mode_defaults(&mut self) {
        self.tier_visibility = tiers_for_mode(self.display_mode);
    }

    fn snapshot(&self) -> ThinkingDisplaySnapshot {
        ThinkingDisplaySnapshot {
            header: self.header.clone(),
            details: self.details.clone(),
            mission: self.mission.clone(),
            plan_explanation: self.plan_explanation.clone(),
            plan: self.plan.clone(),
            subtasks: self.subtasks.clone(),
            reasoning_full: self.reasoning_full.clone(),
            reasoning_pending: self.reasoning_pending.clone(),
            reasoning_buffered: self.reasoning_buffered.clone(),
            reasoning_finalized: self.reasoning_finalized,
            decision_detected: self.decision_detected,
            low_confidence_detected: self.low_confidence_detected,
            last_error_at: self.last_error_at,
            last_progress_at: self.last_progress_at,
            last_reasoning_stream_at: self.last_reasoning_stream_at,
            last_announced_phase: self.last_announced_phase.clone(),
            last_announced_progress_bucket: self.last_announced_progress_bucket,
            display_mode: self.display_mode,
            tier_visibility: self.tier_visibility.clone(),
        }
    }

    fn record_progress(&mut self) {
        self.last_progress_at = Instant::now();
    }

    fn queue_reasoning_delta(&mut self, delta: &str, now: Instant) {
        if self.config.stream_chunk_delay_ms == 0 {
            self.reasoning_pending.push_str(delta);
            self.last_reasoning_stream_at = now;
            return;
        }

        self.reasoning_buffered.push_str(delta);
        self.flush_reasoning_buffer_if_due(now);
    }

    fn flush_reasoning_buffer_if_due(&mut self, now: Instant) {
        if self.reasoning_buffered.is_empty() {
            return;
        }
        let delay = Duration::from_millis(self.config.stream_chunk_delay_ms);
        if delay.is_zero() || now.saturating_duration_since(self.last_reasoning_stream_at) >= delay
        {
            self.flush_reasoning_buffer_at(now);
        }
    }

    fn flush_reasoning_buffer(&mut self) {
        self.flush_reasoning_buffer_at(Instant::now());
    }

    fn flush_reasoning_buffer_at(&mut self, now: Instant) {
        if self.reasoning_buffered.is_empty() {
            return;
        }
        self.reasoning_pending.push_str(&self.reasoning_buffered);
        self.reasoning_buffered.clear();
        self.last_reasoning_stream_at = now;
    }

    fn detect_reasoning_signals(&mut self, delta: &str) {
        let lowered = delta.to_ascii_lowercase();
        if !self.decision_detected && is_decision_signal(&lowered) {
            self.decision_detected = true;
        }
        if !self.low_confidence_detected && is_low_confidence_signal(&lowered) {
            self.low_confidence_detected = true;
        }
    }

    fn maybe_announce_phase_change(&mut self) {
        if !self.config.accessibility.announce_phase_changes {
            return;
        }
        let current_phase = Self::current_phase_title_for(&self.plan);
        if current_phase == self.last_announced_phase {
            return;
        }
        self.last_announced_phase = current_phase.clone();
        if let Some(phase) = current_phase {
            self.app_event_tx.send(AppEvent::InsertHistoryCell(Box::new(
                crate::history_cell::new_info_event(format!("Now working on: {phase}"), None),
            )));
        }
    }

    fn maybe_announce_progress(&mut self) {
        let interval = self.config.accessibility.announce_progress_interval;
        if interval == 0 {
            return;
        }
        let Some(percent) = Self::progress_percent_for(&self.plan) else {
            return;
        };
        let bucket = (percent / interval) * interval;
        if self.last_announced_progress_bucket == Some(bucket) {
            return;
        }
        self.last_announced_progress_bucket = Some(bucket);
        self.app_event_tx.send(AppEvent::InsertHistoryCell(Box::new(
            crate::history_cell::new_info_event(format!("Progress: {bucket}% complete"), None),
        )));
    }

    fn current_phase_title_for(plan: &[PlanItemArg]) -> Option<String> {
        plan.iter()
            .find(|item| matches!(item.status, StepStatus::InProgress))
            .map(|item| item.step.clone())
    }

    fn progress_percent_for(plan: &[PlanItemArg]) -> Option<u8> {
        if plan.is_empty() {
            return None;
        }
        let weights = plan_weights(plan);
        let total: f32 = weights.iter().sum();
        if total <= f32::EPSILON {
            return None;
        }
        let mut completed = 0.0;
        for (item, weight) in plan.iter().zip(weights.iter()) {
            completed += match item.status {
                StepStatus::Completed => *weight,
                StepStatus::InProgress => *weight * PROGRESS_ACTIVE_FRACTION,
                StepStatus::Pending => 0.0,
            };
        }
        let pct = (completed / total).clamp(0.0, 1.0) * 100.0;
        Some(pct.round() as u8)
    }

    fn update_subtask(&mut self, id: &str, status: SubtaskStatus) {
        if let Some(subtask) = self.subtasks.iter_mut().find(|s| s.id == id) {
            subtask.status = status;
        }
        self.trim_subtasks();
    }

    fn update_subtask_label(&mut self, id: &str, label: String) {
        if let Some(subtask) = self.subtasks.iter_mut().find(|s| s.id == id) {
            subtask.label = label;
        }
    }

    fn update_subtasks_for_prefix(&mut self, prefix: &str, status: SubtaskStatus) {
        for subtask in self.subtasks.iter_mut() {
            if subtask.id.starts_with(prefix) {
                subtask.status = status;
            }
        }
        self.trim_subtasks();
    }

    fn push_subtask(&mut self, subtask: Subtask) {
        self.subtasks.push(subtask);
        self.trim_subtasks();
    }

    fn trim_subtasks(&mut self) {
        if self.subtasks.len() <= MAX_SUBTASKS {
            return;
        }
        while self.subtasks.len() > MAX_SUBTASKS {
            if let Some(idx) = self.subtasks.iter().position(|task| {
                matches!(
                    task.status,
                    SubtaskStatus::Complete | SubtaskStatus::Failed | SubtaskStatus::Skipped
                )
            }) {
                self.subtasks.remove(idx);
            } else {
                self.subtasks.remove(0);
            }
        }
    }

    fn reasoning_text_for_render(&self, state: &ThinkingDisplaySnapshot) -> String {
        let mut text = state.reasoning_full.clone();
        if self.config.stream_reasoning {
            text.push_str(&state.reasoning_pending);
        } else if !state.reasoning_finalized {
            text.clear();
        }
        text.trim().to_string()
    }

    fn should_expand_reasoning(&self, state: &ThinkingDisplaySnapshot, now: Instant) -> bool {
        if state.tier_visibility.tier4_visible {
            return true;
        }
        if self.config.auto_expand_on_error && state.last_error_at.is_some() {
            return true;
        }
        if self.config.auto_expand_on_decision && state.decision_detected {
            return true;
        }
        if self.config.auto_expand_on_low_confidence && state.low_confidence_detected {
            return true;
        }
        let stall = now.saturating_duration_since(state.last_progress_at);
        let threshold = Duration::from_secs(self.config.auto_expand_threshold_seconds);
        stall >= threshold && self.config.auto_expand_threshold_seconds > 0
    }

    fn build_lines(&self, width: u16, now: Instant) -> Vec<Line<'static>> {
        let state = if self.streaming_paused {
            self.paused_snapshot
                .as_ref()
                .cloned()
                .unwrap_or_else(|| self.snapshot())
        } else {
            self.snapshot()
        };

        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut tier_visibility = state.tier_visibility.clone();
        if state.display_mode == ThinkingDisplayMode::Zen {
            tier_visibility.tier2_visible = false;
            tier_visibility.tier3_visible = false;
            tier_visibility.tier4_visible = false;
        }

        if tier_visibility.tier1_visible {
            lines.extend(self.render_mission_banner(&state, width, now));
        }
        if self.streaming_paused {
            lines.push(Line::from(vec![
                Span::styled(STATUS_ICON_PAUSED, self.palette.muted),
                " Streaming paused".dim(),
            ]));
        }
        if tier_visibility.tier2_visible {
            lines.extend(self.render_plan_outline(&state, width));
        }
        if tier_visibility.tier3_visible {
            lines.extend(self.render_active_task(&state, width, now));
        }
        if self.should_expand_reasoning(&state, now) {
            lines.extend(self.render_reasoning(&state, width));
        } else if tier_visibility.tier4_visible
            || !self.reasoning_text_for_render(&state).is_empty()
        {
            lines.push(self.collapsed_reasoning_line());
        }
        if self.config.show_keyboard_hints {
            match self.config.keyboard_hint_position {
                ThinkingDisplayKeyboardHintPosition::Bottom => {
                    lines.push(self.render_keyboard_hints());
                }
                ThinkingDisplayKeyboardHintPosition::Inline => {
                    lines.extend(self.render_inline_hints());
                }
                ThinkingDisplayKeyboardHintPosition::None => {}
            }
        }

        lines
    }

    fn render_mission_banner(
        &self,
        state: &ThinkingDisplaySnapshot,
        width: u16,
        now: Instant,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let mission = state
            .mission
            .clone()
            .unwrap_or_else(|| "Current task".to_string());
        if state.display_mode != ThinkingDisplayMode::Zen {
            let header = format!("Task: {mission}");
            lines.extend(wrap_plain_lines(&header, width, Style::default().bold()));
        }

        let percent = Self::progress_percent_for(&state.plan);
        let elapsed = if self.config.show_time_estimates {
            Some(fmt_elapsed_compact(self.elapsed_seconds_at(now)))
        } else {
            None
        };
        if self.config.progress_style != ThinkingDisplayProgressStyle::None {
            lines.push(self.render_progress_line(width, percent, elapsed.as_deref()));
        }
        lines
    }

    fn render_plan_outline(
        &self,
        state: &ThinkingDisplaySnapshot,
        width: u16,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        lines.push(Line::from("Plan".bold()));
        if let Some(note) = state.plan_explanation.as_ref() {
            let note_lines =
                wrap_plain_lines(note, width.saturating_sub(2), Style::default().dim());
            lines.extend(prefix_lines(note_lines, "  ".into(), "  ".into()));
        }

        if state.plan.is_empty() {
            lines.push(Line::from("(plan pending)".dim().italic()));
            return lines;
        }

        for (idx, item) in state.plan.iter().enumerate() {
            let (icon, style) = self.plan_status_style(&item.status);
            let prefix = format!("{icon} {}. ", idx + 1);
            let wrap_width = width.saturating_sub(prefix.width() as u16).max(1) as usize;
            let wrapped = textwrap::wrap(item.step.as_str(), wrap_width);
            let step_lines = wrapped
                .into_iter()
                .map(|text| Line::from(Span::styled(text.to_string(), style)))
                .collect::<Vec<_>>();
            let prefix_span = Span::styled(prefix, style);
            lines.extend(prefix_lines(step_lines, prefix_span.clone(), "  ".into()));
        }

        lines
    }

    fn render_active_task(
        &self,
        state: &ThinkingDisplaySnapshot,
        width: u16,
        now: Instant,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let current_phase = Self::current_phase_title_for(&state.plan);
        let title = current_phase
            .clone()
            .unwrap_or_else(|| state.header.clone());
        let icon = self.spinner_for_style(now);
        lines.push(Line::from(vec![
            icon,
            " ".into(),
            Span::styled(title, self.palette.active.add_modifier(Modifier::BOLD)),
        ]));

        if let Some(phase) = current_phase
            && phase != state.header
        {
            let hint = format!("Current focus: {}", state.header);
            lines.extend(prefix_lines(
                wrap_plain_lines(&hint, width.saturating_sub(4), self.palette.muted),
                "  └ ".dim(),
                "    ".into(),
            ));
        }

        if let Some(details) = state.details.as_ref() {
            lines.extend(prefix_lines(
                wrap_plain_lines(details, width.saturating_sub(4), self.palette.muted),
                "  └ ".dim(),
                "    ".into(),
            ));
        }

        if !state.subtasks.is_empty() {
            lines.push(Line::from("Subtasks:".dim()));
            for subtask in state.subtasks.iter() {
                lines.extend(self.render_subtask(subtask, width));
            }
        }

        lines
    }

    fn render_subtask(&self, subtask: &Subtask, width: u16) -> Vec<Line<'static>> {
        let (icon, style) = self.subtask_status_style(subtask.status);
        let prefix = format!("{icon} ");
        let wrap_width = width.saturating_sub(prefix.width() as u16).max(1) as usize;
        let wrapped = textwrap::wrap(subtask.label.as_str(), wrap_width);
        let lines = wrapped
            .into_iter()
            .map(|text| Line::from(Span::styled(text.to_string(), style)))
            .collect::<Vec<_>>();
        prefix_lines(lines, Span::styled(prefix, style), "  ".into())
    }

    fn render_reasoning(&self, state: &ThinkingDisplaySnapshot, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        lines.push(Line::from("Reasoning".bold()));
        let reasoning = self.reasoning_text_for_render(state);
        if reasoning.is_empty() {
            lines.push(Line::from("(waiting for reasoning)".dim().italic()));
            return lines;
        }
        let wrapped = wrap_plain_lines(&reasoning, width.saturating_sub(2), self.palette.muted);
        lines.extend(prefix_lines(wrapped, "  ".into(), "  ".into()));
        lines
    }

    fn collapsed_reasoning_line(&self) -> Line<'static> {
        Line::from("▸ Reasoning (press 4 to expand)".dim())
    }

    fn render_inline_hints(&self) -> Vec<Line<'static>> {
        vec![self.render_keyboard_hints()]
    }

    fn render_keyboard_hints(&self) -> Line<'static> {
        let mut spans: Vec<Span<'static>> = vec![
            "Hints: ".dim(),
            key_hint::plain(KeyCode::Tab).into(),
            " mode  ".dim(),
            Span::from("1-4").dim(),
            " tiers  ".dim(),
            key_hint::plain(KeyCode::Char(' ')).into(),
            " pause  ".dim(),
        ];
        if self.show_interrupt_hint {
            spans.extend([key_hint::plain(KeyCode::Esc).into(), " interrupt".dim()]);
        }
        Line::from(spans)
    }

    fn render_progress_line(
        &self,
        width: u16,
        percent: Option<u8>,
        elapsed: Option<&str>,
    ) -> Line<'static> {
        let mut spans = Vec::new();
        let percent_text = percent.map(|p| format!("{p}%"));
        let elapsed_text = elapsed.map(|s| format!("({s})"));

        let mut reserved = 0usize;
        if let Some(text) = percent_text.as_ref()
            && matches!(
                self.config.progress_style,
                ThinkingDisplayProgressStyle::Percentage | ThinkingDisplayProgressStyle::Both
            )
        {
            reserved += text.width() + 1;
        }
        if let Some(text) = elapsed_text.as_ref()
            && self.config.show_time_estimates
        {
            reserved += text.width() + 1;
        }

        let available = width.saturating_sub(reserved as u16) as usize;
        let bar_width = if matches!(
            self.config.progress_style,
            ThinkingDisplayProgressStyle::Bar | ThinkingDisplayProgressStyle::Both
        ) && available >= PROGRESS_BAR_MIN_WIDTH
        {
            Some(available)
        } else {
            None
        };

        if let Some(bar_width) = bar_width {
            spans.push("[".dim());
            let pct = percent.unwrap_or(0) as usize;
            let filled = ((bar_width.saturating_sub(2)) * pct) / 100;
            let empty = bar_width.saturating_sub(2).saturating_sub(filled);
            spans.push(Span::styled("#".repeat(filled), self.palette.active));
            spans.push(Span::from("-".repeat(empty)).dim());
            spans.push("]".dim());
        }

        if let Some(text) = percent_text {
            if !spans.is_empty() {
                spans.push(" ".into());
            }
            spans.push(Span::from(text).dim());
        }

        if let Some(text) = elapsed_text {
            if !spans.is_empty() {
                spans.push(" ".into());
            }
            spans.push(Span::from(text).dim());
        }

        if spans.is_empty() {
            spans.push(Span::from("Working...").dim());
        }

        Line::from(spans)
    }

    fn spinner_for_style(&self, now: Instant) -> Span<'static> {
        match self.config.spinner_style {
            ThinkingDisplaySpinnerStyle::Dots => {
                spinner(Some(self.last_resume_at), self.animations_enabled())
            }
            ThinkingDisplaySpinnerStyle::Line => {
                if !self.animations_enabled() {
                    return "|".dim();
                }
                let frames = ["-", "\\", "|", "/"];
                let elapsed = now.saturating_duration_since(self.last_resume_at);
                let idx = ((elapsed.as_millis() / 120) % frames.len() as u128) as usize;
                Span::from(frames[idx])
            }
            ThinkingDisplaySpinnerStyle::Pulse => {
                if !self.animations_enabled() {
                    return "•".dim();
                }
                let frames = ["·", "•", "●", "•"];
                let elapsed = now.saturating_duration_since(self.last_resume_at);
                let idx = ((elapsed.as_millis() / 200) % frames.len() as u128) as usize;
                Span::from(frames[idx])
            }
            ThinkingDisplaySpinnerStyle::None => " ".into(),
        }
    }

    fn plan_status_style(&self, status: &StepStatus) -> (&'static str, Style) {
        match status {
            StepStatus::Completed => (STATUS_ICON_COMPLETE, self.palette.complete.dim()),
            StepStatus::InProgress => (STATUS_ICON_ACTIVE, self.palette.active),
            StepStatus::Pending => (STATUS_ICON_PENDING, self.palette.muted),
        }
    }

    fn subtask_status_style(&self, status: SubtaskStatus) -> (&'static str, Style) {
        match status {
            SubtaskStatus::Pending => (STATUS_ICON_PENDING, self.palette.muted),
            SubtaskStatus::Active => (STATUS_ICON_ACTIVE, self.palette.active),
            SubtaskStatus::Complete => (STATUS_ICON_COMPLETE, self.palette.complete),
            SubtaskStatus::Failed => (STATUS_ICON_FAILED, self.palette.error),
            SubtaskStatus::Paused => (STATUS_ICON_PAUSED, self.palette.muted),
            SubtaskStatus::Retrying => (STATUS_ICON_RETRYING, self.palette.warning),
            SubtaskStatus::Skipped => (STATUS_ICON_SKIPPED, self.palette.muted),
        }
    }

    fn animations_enabled(&self) -> bool {
        self.config.enable_animations
    }

    pub(crate) fn current_phase_title(&self) -> Option<String> {
        Self::current_phase_title_for(&self.plan)
    }
}

impl Renderable for StatusIndicatorWidget {
    fn desired_height(&self, width: u16) -> u16 {
        let lines = self.build_lines(width, Instant::now());
        u16::try_from(lines.len()).unwrap_or(u16::MAX)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }

        if self.animations_enabled() {
            self.frame_requester
                .schedule_frame_in(Duration::from_millis(32));
        }

        let mut lines = self.build_lines(area.width, Instant::now());
        let max = area.height as usize;
        if lines.len() > max {
            lines.truncate(max);
        }
        Paragraph::new(Text::from(lines)).render_ref(area, buf);
    }
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_decision_signal(lowered: &str) -> bool {
    lowered.contains("decision")
        || lowered.contains("deciding")
        || lowered.contains("trade-off")
        || lowered.contains("choose")
        || lowered.contains("choosing")
}

fn is_low_confidence_signal(lowered: &str) -> bool {
    lowered.contains("not sure")
        || lowered.contains("unsure")
        || lowered.contains("low confidence")
        || lowered.contains("uncertain")
        || lowered.contains("might be")
}

fn plan_weights(plan: &[PlanItemArg]) -> Vec<f32> {
    plan.iter()
        .map(|item| {
            let words = item.step.split_whitespace().count().max(1) as f32;
            words.sqrt().max(1.0)
        })
        .collect()
}

fn tiers_for_mode(mode: ThinkingDisplayMode) -> ThinkingDisplayTiers {
    match mode {
        ThinkingDisplayMode::Minimal => ThinkingDisplayTiers {
            tier1_visible: true,
            tier2_visible: false,
            tier3_visible: false,
            tier4_visible: false,
        },
        ThinkingDisplayMode::Standard => ThinkingDisplayTiers {
            tier1_visible: true,
            tier2_visible: true,
            tier3_visible: true,
            tier4_visible: false,
        },
        ThinkingDisplayMode::Verbose => ThinkingDisplayTiers {
            tier1_visible: true,
            tier2_visible: true,
            tier3_visible: true,
            tier4_visible: true,
        },
        ThinkingDisplayMode::Zen => ThinkingDisplayTiers {
            tier1_visible: true,
            tier2_visible: false,
            tier3_visible: false,
            tier4_visible: false,
        },
    }
}

fn palette_from_config(config: &ThinkingDisplayConfig) -> ThinkingDisplayPalette {
    let active = parse_color(&config.colors.active).unwrap_or(Color::Cyan);
    let complete = parse_color(&config.colors.complete).unwrap_or(Color::Green);
    let error = parse_color(&config.colors.error).unwrap_or(Color::Red);
    let warning = parse_color(&config.colors.warning).unwrap_or(Color::Yellow);

    let mut active_style = Style::default().fg(active);
    let mut complete_style = Style::default().fg(complete);
    let mut error_style = Style::default().fg(error);
    let mut warning_style = Style::default().fg(warning);
    if config.accessibility.high_contrast_mode {
        active_style = active_style.add_modifier(Modifier::BOLD);
        complete_style = complete_style.add_modifier(Modifier::BOLD);
        error_style = error_style.add_modifier(Modifier::BOLD);
        warning_style = warning_style.add_modifier(Modifier::BOLD);
    }

    ThinkingDisplayPalette {
        active: active_style,
        complete: complete_style,
        error: error_style,
        warning: warning_style,
        muted: Style::default().dim(),
    }
}

fn parse_color(value: &Option<String>) -> Option<Color> {
    let value = value.as_ref()?.trim();
    if value.is_empty() {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "black" => return Some(Color::Black),
        "red" => return Some(Color::Red),
        "green" => return Some(Color::Green),
        "yellow" => return Some(Color::Yellow),
        "blue" => return Some(Color::Blue),
        "magenta" => return Some(Color::Magenta),
        "cyan" => return Some(Color::Cyan),
        "gray" | "grey" => return Some(Color::Gray),
        "dark_gray" | "dark_grey" => return Some(Color::DarkGray),
        "white" => return Some(Color::White),
        _ => {}
    }

    let trimmed = lower.trim_start_matches('#');
    if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
        let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
        let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
        return Some(best_color((r, g, b)));
    }

    let idx = trimmed.parse::<usize>().ok()?;
    color_from_index(idx)
}

fn color_from_index(idx: usize) -> Option<Color> {
    match idx {
        0 => Some(Color::Black),
        1 => Some(Color::Red),
        2 => Some(Color::Green),
        3 => Some(Color::Yellow),
        4 => Some(Color::Blue),
        5 => Some(Color::Magenta),
        6 => Some(Color::Cyan),
        7 => Some(Color::Gray),
        8 => Some(Color::DarkGray),
        9 => Some(Color::LightRed),
        10 => Some(Color::LightGreen),
        11 => Some(Color::LightYellow),
        12 => Some(Color::LightBlue),
        13 => Some(Color::LightMagenta),
        14 => Some(Color::LightCyan),
        15 => Some(Color::White),
        _ => XTERM_COLORS.get(idx).copied().map(best_color),
    }
}

fn wrap_plain_lines(text: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let width = usize::from(width);
    textwrap::wrap(text, width)
        .into_iter()
        .map(|line| Line::from(Span::styled(line.to_string(), style)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_event::AppEvent;
    use crate::app_event_sender::AppEventSender;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::Duration;
    use std::time::Instant;
    use tokio::sync::mpsc::unbounded_channel;

    use pretty_assertions::assert_eq;

    fn widget_for_test() -> StatusIndicatorWidget {
        let (tx_raw, _rx) = unbounded_channel::<AppEvent>();
        let tx = AppEventSender::new(tx_raw);
        let config = ThinkingDisplayConfig::default();
        StatusIndicatorWidget::new(
            tx,
            crate::tui::FrameRequester::test_dummy(),
            config,
            PathBuf::new(),
        )
    }

    #[test]
    fn fmt_elapsed_compact_formats_seconds_minutes_hours() {
        assert_eq!(fmt_elapsed_compact(0), "0s");
        assert_eq!(fmt_elapsed_compact(1), "1s");
        assert_eq!(fmt_elapsed_compact(59), "59s");
        assert_eq!(fmt_elapsed_compact(60), "1m 00s");
        assert_eq!(fmt_elapsed_compact(61), "1m 01s");
        assert_eq!(fmt_elapsed_compact(3 * 60 + 5), "3m 05s");
        assert_eq!(fmt_elapsed_compact(59 * 60 + 59), "59m 59s");
        assert_eq!(fmt_elapsed_compact(3600), "1h 00m 00s");
        assert_eq!(fmt_elapsed_compact(3600 + 60 + 1), "1h 01m 01s");
        assert_eq!(fmt_elapsed_compact(25 * 3600 + 2 * 60 + 3), "25h 02m 03s");
    }

    #[test]
    fn renders_default_banner() {
        let w = widget_for_test();
        let mut terminal = Terminal::new(TestBackend::new(60, 4)).expect("terminal");
        terminal
            .draw(|f| w.render(f.area(), f.buffer_mut()))
            .expect("draw");
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn renders_plan_and_subtasks() {
        let mut w = widget_for_test();
        w.set_mission("Refactor auth to OAuth".to_string());
        w.update_plan(
            UpdatePlanArgs {
                explanation: Some("Draft plan".to_string()),
                plan: vec![
                    PlanItemArg {
                        step: "Analyze current auth".to_string(),
                        status: StepStatus::Completed,
                    },
                    PlanItemArg {
                        step: "Design token storage".to_string(),
                        status: StepStatus::InProgress,
                    },
                ],
            },
            false,
        );
        w.on_exec_begin(
            "1".to_string(),
            &["rg".to_string(), "auth".to_string()],
            &[ParsedCommand::Search {
                cmd: "rg auth".to_string(),
                query: Some("auth".to_string()),
                path: Some("src".to_string()),
            }],
        );

        let mut terminal = Terminal::new(TestBackend::new(70, 12)).expect("terminal");
        terminal
            .draw(|f| w.render(f.area(), f.buffer_mut()))
            .expect("draw");
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn timer_pauses_when_requested() {
        let mut widget = widget_for_test();
        let baseline = Instant::now();
        widget.last_resume_at = baseline;

        let before_pause = widget.elapsed_seconds_at(baseline + Duration::from_secs(5));
        assert_eq!(before_pause, 5);

        widget.pause_timer_at(baseline + Duration::from_secs(5));
        let paused_elapsed = widget.elapsed_seconds_at(baseline + Duration::from_secs(10));
        assert_eq!(paused_elapsed, before_pause);

        widget.resume_timer_at(baseline + Duration::from_secs(10));
        let after_resume = widget.elapsed_seconds_at(baseline + Duration::from_secs(13));
        assert_eq!(after_resume, before_pause + 3);
    }
}
