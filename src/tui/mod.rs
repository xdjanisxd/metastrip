use crate::core::handler::HandlerRegistry;
use crate::core::model::{CleanMode, CleanOptions, FileReport, RiskLevel};
use crate::core::scanner::{clean_file, scan_path, ScanOptions};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use ratatui::{Frame, Terminal};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Normal,
    Filter,
    ChangePath,
    ConfirmClean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusPane {
    FileList,
    Inspector,
}

#[derive(Debug, Clone)]
struct PathSuggestion {
    display: String,
    full_input: String,
    is_dir: bool,
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen);
    }
}

struct App {
    root: PathBuf,
    scan_opts: ScanOptions,
    registry: HandlerRegistry,
    reports: Vec<FileReport>,
    filtered_indices: Vec<usize>,
    selected_idx: usize,
    list_state: ListState,
    marked: HashSet<usize>,
    clean_mode: CleanMode,
    keep_orientation: bool,
    filter_query: String,
    path_input: String,
    path_suggestions: Vec<PathSuggestion>,
    path_suggestion_idx: usize,
    path_suggestion_state: ListState,
    path_suggestion_touched: bool,
    input_mode: InputMode,
    focus: FocusPane,
    only_risky: bool,
    status_message: String,
    detail_selected_idx: usize,
    detail_state: ListState,
    should_quit: bool,
}

impl App {
    fn new(root: PathBuf, scan_opts: ScanOptions) -> Self {
        let registry = HandlerRegistry::with_default_handlers();
        let reports = scan_path(&root, &registry, &scan_opts);
        let initial_count = reports.len();
        let risky_count = reports
            .iter()
            .filter(|r| r.risk != RiskLevel::Clean)
            .count();

        let mut app = Self {
            root,
            scan_opts,
            registry,
            reports,
            filtered_indices: Vec::new(),
            selected_idx: 0,
            list_state: ListState::default(),
            marked: HashSet::new(),
            clean_mode: CleanMode::SafeCopy,
            keep_orientation: true,
            filter_query: String::new(),
            path_input: String::new(),
            path_suggestions: Vec::new(),
            path_suggestion_idx: 0,
            path_suggestion_state: ListState::default(),
            path_suggestion_touched: false,
            input_mode: InputMode::Normal,
            focus: FocusPane::FileList,
            only_risky: false,
            status_message: format!(
                "Scanned {initial_count} file(s) ({risky_count} with sensitive metadata)."
            ),
            detail_selected_idx: 0,
            detail_state: ListState::default(),
            should_quit: false,
        };
        app.apply_filter();
        app
    }

    fn reset_detail_selection(&mut self) {
        let has_entries = self
            .selected_report()
            .is_some_and(|r| !r.entries.is_empty());
        self.detail_selected_idx = 0;
        if has_entries {
            self.detail_state.select(Some(0));
        } else {
            self.detail_state.select(None);
        }
    }

    fn detail_entries_len(&self) -> usize {
        self.selected_report().map_or(0, |r| r.entries.len())
    }

    fn apply_filter(&mut self) {
        let query = self.filter_query.to_ascii_lowercase();
        let previously_selected_report = self.selected_report_idx();

        self.filtered_indices = self
            .reports
            .iter()
            .enumerate()
            .filter(|(_, report)| {
                if self.only_risky && report.risk == RiskLevel::Clean {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                let rel = display_rel_path(&report.path, &self.root).to_ascii_lowercase();
                let fmt = report.format.to_string().to_ascii_lowercase();
                let risk = report.risk.to_string().to_ascii_lowercase();
                rel.contains(&query) || fmt.contains(&query) || risk.contains(&query)
            })
            .map(|(idx, _)| idx)
            .collect();

        if self.filtered_indices.is_empty() {
            self.selected_idx = 0;
            self.list_state.select(None);
            self.reset_detail_selection();
            return;
        }

        if let Some(prev_report) = previously_selected_report {
            if let Some(pos) = self
                .filtered_indices
                .iter()
                .position(|&idx| idx == prev_report)
            {
                self.selected_idx = pos;
                self.list_state.select(Some(pos));
                let len = self.detail_entries_len();
                if len == 0 {
                    self.detail_selected_idx = 0;
                    self.detail_state.select(None);
                } else {
                    self.detail_selected_idx = self.detail_selected_idx.min(len - 1);
                    self.detail_state.select(Some(self.detail_selected_idx));
                }
                return;
            }
        }

        if self.selected_idx >= self.filtered_indices.len() {
            self.selected_idx = self.filtered_indices.len() - 1;
        }
        self.list_state.select(Some(self.selected_idx));
        self.reset_detail_selection();
    }

    fn selected_report_idx(&self) -> Option<usize> {
        self.filtered_indices.get(self.selected_idx).copied()
    }

    fn selected_report(&self) -> Option<&FileReport> {
        self.selected_report_idx().and_then(|i| self.reports.get(i))
    }

    fn move_down(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let next = (self.selected_idx + 1).min(self.filtered_indices.len() - 1);
        if next != self.selected_idx {
            self.selected_idx = next;
            self.list_state.select(Some(next));
            self.reset_detail_selection();
        }
    }

    fn move_up(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let prev = self.selected_idx.saturating_sub(1);
        if prev != self.selected_idx {
            self.selected_idx = prev;
            self.list_state.select(Some(prev));
            self.reset_detail_selection();
        }
    }

    fn move_top(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }
        self.selected_idx = 0;
        self.list_state.select(Some(0));
        self.reset_detail_selection();
    }

    fn move_bottom(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let last = self.filtered_indices.len() - 1;
        self.selected_idx = last;
        self.list_state.select(Some(last));
        self.reset_detail_selection();
    }

    fn is_permanently_preserved(key: &str) -> bool {
        matches!(key, "ICC:Profile" | "PNG:pHYs")
    }

    fn toggle_detail_entry(&mut self) {
        let Some(report_idx) = self.selected_report_idx() else {
            return;
        };
        let detail_idx = self.detail_selected_idx;
        let Some(report) = self.reports.get_mut(report_idx) else {
            return;
        };
        let Some(entry) = report.entries.get_mut(detail_idx) else {
            return;
        };

        if Self::is_permanently_preserved(&entry.key) {
            self.status_message = format!(
                "{} is always preserved (structural/color profile)",
                entry.key
            );
            return;
        }

        entry.will_remove = !entry.will_remove;
        let state = if entry.will_remove {
            "REMOVE (-)"
        } else {
            "KEEP (=)"
        };
        self.status_message = format!("{} -> {state}", entry.key);
    }

    fn toggle_mark(&mut self) {
        if let Some(report_idx) = self.selected_report_idx() {
            if !self.marked.remove(&report_idx) {
                self.marked.insert(report_idx);
            }
        }
    }

    fn toggle_mark_risky(&mut self) {
        let risky_indices: Vec<usize> = self
            .filtered_indices
            .iter()
            .copied()
            .filter(|&idx| {
                self.reports
                    .get(idx)
                    .is_some_and(|r| r.risk != RiskLevel::Clean && r.error.is_none())
            })
            .collect();

        if risky_indices.is_empty() {
            self.status_message = "No risky files in the current view to mark.".to_string();
            return;
        }

        let all_marked = risky_indices.iter().all(|idx| self.marked.contains(idx));
        if all_marked {
            for idx in &risky_indices {
                self.marked.remove(idx);
            }
            self.status_message = format!("Unmarked {} risky file(s).", risky_indices.len());
        } else {
            let count = risky_indices.len();
            for idx in risky_indices {
                self.marked.insert(idx);
            }
            self.status_message = format!("Marked {count} risky file(s).");
        }
    }

    fn clean_target_indices(&self) -> Vec<usize> {
        if !self.marked.is_empty() {
            let mut targets: Vec<usize> = self
                .marked
                .iter()
                .copied()
                .filter(|&idx| idx < self.reports.len())
                .collect();
            targets.sort_unstable();
            targets
        } else if let Some(idx) = self.selected_report_idx() {
            vec![idx]
        } else {
            Vec::new()
        }
    }

    fn rescan(&mut self) {
        self.reports = scan_path(&self.root, &self.registry, &self.scan_opts);
        self.marked.clear();
        self.selected_idx = 0;
        self.detail_selected_idx = 0;
        self.detail_state.select(None);
        self.apply_filter();
        let total = self.reports.len();
        let risky = self
            .reports
            .iter()
            .filter(|r| r.risk != RiskLevel::Clean)
            .count();
        self.status_message =
            format!("Rescanned {total} file(s) ({risky} with sensitive metadata).");
    }

    fn execute_clean(&mut self) {
        let targets = self.clean_target_indices();
        if targets.is_empty() {
            self.status_message = "No files selected to clean.".to_string();
            return;
        }

        let mut cleaned_ok = 0usize;
        let mut total_removed = 0usize;
        let mut errors: Vec<String> = Vec::new();
        let mut last_output_dir: Option<PathBuf> = None;

        for idx in targets {
            let Some(report) = self.reports.get(idx) else {
                continue;
            };
            let keep_keys: HashSet<String> = report
                .entries
                .iter()
                .filter(|e| !e.will_remove)
                .map(|e| e.key.clone())
                .collect();
            let keep_orientation = report
                .entries
                .iter()
                .find(|e| e.key == "EXIF:Orientation")
                .map_or(self.keep_orientation, |e| !e.will_remove);
            let opts = CleanOptions {
                mode: self.clean_mode,
                output_dir: None,
                keep_orientation,
                dry_run: false,
                keep_keys,
            };
            match clean_file(&report.path, &self.root, &self.registry, &opts) {
                Ok(clean_report) => {
                    cleaned_ok += 1;
                    total_removed += clean_report.removed_count;
                    if let Some(parent) = clean_report.output_path.parent() {
                        last_output_dir = Some(parent.to_path_buf());
                    }
                }
                Err(err) => {
                    let name = display_rel_path(&report.path, &self.root);
                    errors.push(format!("{name}: {err}"));
                }
            }
        }

        self.marked.clear();

        let mode_dest = match self.clean_mode {
            CleanMode::SafeCopy => {
                if let Some(dir) = last_output_dir {
                    format!(" -> {}", display_rel_path(&dir, &self.root))
                } else {
                    " -> ./metastrip_clean".to_string()
                }
            }
            CleanMode::InPlace => " (in-place)".to_string(),
        };

        if self.clean_mode == CleanMode::InPlace {
            self.reports = scan_path(&self.root, &self.registry, &self.scan_opts);
            self.detail_selected_idx = 0;
            self.detail_state.select(None);
            self.apply_filter();
        }

        if errors.is_empty() {
            self.status_message = format!(
                "Cleaned {cleaned_ok} file(s), removed {total_removed} metadata entry(s){mode_dest}."
            );
        } else {
            let first = errors
                .first()
                .map(String::as_str)
                .unwrap_or("unknown error");
            self.status_message = format!(
                "Cleaned {cleaned_ok} file(s) ({total_removed} removed){mode_dest}; {} error(s): {first}",
                errors.len()
            );
        }
    }

    fn move_detail_down(&mut self, amount: usize) {
        let len = self.detail_entries_len();
        if len == 0 {
            return;
        }
        let next = self.detail_selected_idx.saturating_add(amount).min(len - 1);
        self.detail_selected_idx = next;
        self.detail_state.select(Some(next));
    }

    fn move_detail_up(&mut self, amount: usize) {
        let len = self.detail_entries_len();
        if len == 0 {
            return;
        }
        let prev = self.detail_selected_idx.saturating_sub(amount);
        self.detail_selected_idx = prev;
        self.detail_state.select(Some(prev));
    }

    fn move_detail_top(&mut self) {
        if self.detail_entries_len() == 0 {
            return;
        }
        self.detail_selected_idx = 0;
        self.detail_state.select(Some(0));
    }

    fn move_detail_bottom(&mut self) {
        let len = self.detail_entries_len();
        if len == 0 {
            return;
        }
        self.detail_selected_idx = len - 1;
        self.detail_state.select(Some(len - 1));
    }

    fn change_root_path(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.status_message = "Path change cancelled (empty path).".to_string();
            return;
        }

        let expanded = expand_tilde(trimmed);
        if !expanded.exists() {
            self.status_message = format!("Path not found: {}", expanded.display());
            return;
        }

        self.root = expanded;
        self.filter_query.clear();
        self.marked.clear();
        self.focus = FocusPane::FileList;
        self.rescan();
        self.status_message = format!(
            "Opened '{}' — {} file(s) ({} with sensitive metadata).",
            self.root.display(),
            self.reports.len(),
            self.reports
                .iter()
                .filter(|r| r.risk != RiskLevel::Clean)
                .count()
        );
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }

        match self.input_mode {
            InputMode::Normal => self.handle_normal_key(key),
            InputMode::Filter => self.handle_filter_key(key),
            InputMode::ChangePath => self.handle_path_key(key),
            InputMode::ConfirmClean => self.handle_confirm_key(key),
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    self.should_quit = true;
                    return;
                }
                KeyCode::Char('d') => {
                    self.move_detail_down(10);
                    return;
                }
                KeyCode::Char('u') => {
                    self.move_detail_up(10);
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('h') | KeyCode::Left => {
                self.focus = FocusPane::FileList;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.focus = FocusPane::Inspector;
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    FocusPane::FileList => FocusPane::Inspector,
                    FocusPane::Inspector => FocusPane::FileList,
                };
            }
            KeyCode::Char('j') | KeyCode::Down => match self.focus {
                FocusPane::FileList => self.move_down(),
                FocusPane::Inspector => self.move_detail_down(1),
            },
            KeyCode::Char('k') | KeyCode::Up => match self.focus {
                FocusPane::FileList => self.move_up(),
                FocusPane::Inspector => self.move_detail_up(1),
            },
            KeyCode::Char('g') | KeyCode::Home => match self.focus {
                FocusPane::FileList => self.move_top(),
                FocusPane::Inspector => self.move_detail_top(),
            },
            KeyCode::Char('G') | KeyCode::End => match self.focus {
                FocusPane::FileList => self.move_bottom(),
                FocusPane::Inspector => self.move_detail_bottom(),
            },
            KeyCode::Char('J') => self.move_detail_down(1),
            KeyCode::Char('K') => self.move_detail_up(1),
            KeyCode::PageDown => self.move_detail_down(10),
            KeyCode::PageUp => self.move_detail_up(10),
            KeyCode::Char('p') => {
                let mut initial = self.root.display().to_string();
                if self.root.is_dir() && !initial.ends_with('/') {
                    initial.push('/');
                }
                self.path_input = initial;
                self.refresh_path_suggestions();
                self.input_mode = InputMode::ChangePath;
            }
            KeyCode::Char(' ') => match self.focus {
                FocusPane::Inspector => self.toggle_detail_entry(),
                FocusPane::FileList => self.toggle_mark(),
            },
            KeyCode::Char('a') => self.toggle_mark_risky(),
            KeyCode::Char('c') => {
                if self.clean_target_indices().is_empty() {
                    self.status_message = "No file selected to clean.".to_string();
                } else {
                    self.input_mode = InputMode::ConfirmClean;
                }
            }
            KeyCode::Char('m') => {
                self.clean_mode = match self.clean_mode {
                    CleanMode::SafeCopy => CleanMode::InPlace,
                    CleanMode::InPlace => CleanMode::SafeCopy,
                };
                self.status_message = match self.clean_mode {
                    CleanMode::SafeCopy => {
                        "Mode: SAFE COPY (writes cleaned files to ./metastrip_clean).".to_string()
                    }
                    CleanMode::InPlace => {
                        "Mode: IN-PLACE (WARNING: overwrites original files!).".to_string()
                    }
                };
            }
            KeyCode::Char('o') => {
                self.keep_orientation = !self.keep_orientation;
                for report in &mut self.reports {
                    for entry in &mut report.entries {
                        if entry.key == "EXIF:Orientation" {
                            entry.will_remove = !self.keep_orientation;
                        }
                    }
                }
                let state = if self.keep_orientation {
                    "Keep"
                } else {
                    "Strip"
                };
                self.status_message = format!("EXIF Orientation: {state}.");
            }
            KeyCode::Char('f') => {
                self.only_risky = !self.only_risky;
                self.apply_filter();
                let label = if self.only_risky {
                    "Risky files only"
                } else {
                    "All files"
                };
                self.status_message =
                    format!("Filter: {label} ({} shown).", self.filtered_indices.len());
            }
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Filter;
            }
            KeyCode::Char('r') => self.rescan(),
            KeyCode::Esc => {
                if !self.filter_query.is_empty() {
                    self.filter_query.clear();
                    self.apply_filter();
                    self.status_message = "Cleared search filter.".to_string();
                } else if !self.marked.is_empty() {
                    self.marked.clear();
                    self.status_message = "Cleared all marks.".to_string();
                }
            }
            _ => {}
        }
    }

    fn handle_filter_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
                self.status_message = if self.filter_query.is_empty() {
                    "Filter cleared.".to_string()
                } else {
                    format!(
                        "Filter '{}' ({} match(es)).",
                        self.filter_query,
                        self.filtered_indices.len()
                    )
                };
            }
            KeyCode::Esc => {
                self.filter_query.clear();
                self.apply_filter();
                self.input_mode = InputMode::Normal;
                self.status_message = "Filter cancelled.".to_string();
            }
            KeyCode::Backspace => {
                self.filter_query.pop();
                self.apply_filter();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.filter_query.push(c);
                self.apply_filter();
            }
            _ => {}
        }
    }

    fn refresh_path_suggestions(&mut self) {
        self.path_suggestions = compute_path_suggestions(&self.path_input);
        self.path_suggestion_idx = 0;
        self.path_suggestion_touched = false;
        if self.path_suggestions.is_empty() {
            self.path_suggestion_state.select(None);
        } else {
            self.path_suggestion_state.select(Some(0));
        }
    }

    fn move_path_suggestion_down(&mut self) {
        if self.path_suggestions.is_empty() {
            return;
        }
        self.path_suggestion_idx =
            (self.path_suggestion_idx + 1).min(self.path_suggestions.len() - 1);
        self.path_suggestion_state
            .select(Some(self.path_suggestion_idx));
        self.path_suggestion_touched = true;
    }

    fn move_path_suggestion_up(&mut self) {
        if self.path_suggestions.is_empty() {
            return;
        }
        self.path_suggestion_idx = self.path_suggestion_idx.saturating_sub(1);
        self.path_suggestion_state
            .select(Some(self.path_suggestion_idx));
        self.path_suggestion_touched = true;
    }

    fn accept_path_suggestion(&mut self) {
        if let Some(s) = self.path_suggestions.get(self.path_suggestion_idx).cloned() {
            self.path_input = s.full_input;
            self.refresh_path_suggestions();
        }
    }

    fn handle_path_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('u') => {
                    self.path_input.clear();
                    self.refresh_path_suggestions();
                    return;
                }
                KeyCode::Char('n') | KeyCode::Char('j') => {
                    self.move_path_suggestion_down();
                    return;
                }
                KeyCode::Char('p') | KeyCode::Char('k') => {
                    self.move_path_suggestion_up();
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Down => self.move_path_suggestion_down(),
            KeyCode::Up => self.move_path_suggestion_up(),
            KeyCode::Tab => self.accept_path_suggestion(),
            KeyCode::Enter => {
                let target = if self.path_suggestion_touched {
                    self.path_suggestions
                        .get(self.path_suggestion_idx)
                        .map(|s| s.full_input.clone())
                        .unwrap_or_else(|| self.path_input.clone())
                } else {
                    let expanded = expand_tilde(self.path_input.trim());
                    if expanded.exists() {
                        self.path_input.clone()
                    } else if let Some(first) = self.path_suggestions.first() {
                        first.full_input.clone()
                    } else {
                        self.path_input.clone()
                    }
                };
                self.input_mode = InputMode::Normal;
                self.change_root_path(&target);
            }
            KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.status_message = "Path change cancelled.".to_string();
            }
            KeyCode::Backspace => {
                self.path_input.pop();
                self.refresh_path_suggestions();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.path_input.push(c);
                self.refresh_path_suggestions();
            }
            _ => {}
        }
    }

    fn handle_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
                self.execute_clean();
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.status_message = "Clean cancelled.".to_string();
            }
            _ => {}
        }
    }
}

pub fn run(root: PathBuf, opts: ScanOptions) -> Result<(), Box<dyn std::error::Error>> {
    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut app = App::new(root, opts);

    while !app.should_quit {
        terminal.draw(|frame| draw_ui(frame, &mut app))?;

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                app.handle_key(key);
            }
        }
    }

    let _ = terminal.show_cursor();
    Ok(())
}

fn draw_ui(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .split(area);

    draw_header(frame, chunks[0], app);
    draw_body(frame, chunks[1], app);
    draw_footer(frame, chunks[2], app);

    if app.input_mode == InputMode::ConfirmClean {
        draw_confirm_modal(frame, area, app);
    } else if app.input_mode == InputMode::ChangePath {
        draw_path_modal(frame, area, app);
    }
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let total = app.reports.len();
    let high = app
        .reports
        .iter()
        .filter(|r| r.risk == RiskLevel::High)
        .count();
    let med = app
        .reports
        .iter()
        .filter(|r| r.risk == RiskLevel::Medium)
        .count();
    let clean = app
        .reports
        .iter()
        .filter(|r| r.risk == RiskLevel::Clean)
        .count();

    let (mode_label, mode_style) = match app.clean_mode {
        CleanMode::SafeCopy => (
            " SAFE COPY -> ./metastrip_clean ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        CleanMode::InPlace => (
            " IN-PLACE ",
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ),
    };

    let orient_label = if app.keep_orientation {
        "Keep"
    } else {
        "Strip"
    };
    let orient_color = if app.keep_orientation {
        Color::Cyan
    } else {
        Color::Yellow
    };

    let root_str = truncate_str(&app.root.display().to_string(), 42);

    let line = Line::from(vec![
        Span::styled(
            " metastrip ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(root_str, Style::default().fg(Color::White)),
        Span::raw("  |  "),
        Span::styled(
            format!("Total:{total}"),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("High:{high}"),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!("Med:{med}"),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(format!("Clean:{clean}"), Style::default().fg(Color::Green)),
        Span::raw("  |  "),
        Span::styled(mode_label, mode_style),
        Span::raw("  "),
        Span::styled(
            format!("Orient:{orient_label}"),
            Style::default().fg(orient_color),
        ),
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let header = Paragraph::new(line).block(block);
    frame.render_widget(header, area);
}

fn draw_body(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
        .split(area);

    draw_file_list(frame, panes[0], app);
    draw_inspector(frame, panes[1], app);
}

fn draw_file_list(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let marked_count = app.marked.len();
    let is_focused = app.focus == FocusPane::FileList;
    let focus_prefix = if is_focused { "▸ " } else { "" };
    let title = if app.only_risky {
        format!(
            " {focus_prefix}Scanned Files ({}/{}, risky only, {marked_count} marked) ",
            app.filtered_indices.len(),
            app.reports.len()
        )
    } else {
        format!(
            " {focus_prefix}Scanned Files ({}/{}, {marked_count} marked) ",
            app.filtered_indices.len(),
            app.reports.len()
        )
    };

    let border_style = if is_focused {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(border_style);

    if app.filtered_indices.is_empty() {
        let msg = if app.reports.is_empty() {
            "No supported files found."
        } else {
            "No files match the current filter."
        };
        let empty = Paragraph::new(msg)
            .style(Style::default().fg(Color::DarkGray))
            .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let max_path_len = area.width.saturating_sub(24) as usize;
    let items: Vec<ListItem<'_>> = app
        .filtered_indices
        .iter()
        .filter_map(|&report_idx| {
            let report = app.reports.get(report_idx)?;
            let is_marked = app.marked.contains(&report_idx);
            let check = if is_marked { "[x]" } else { "[ ]" };
            let check_style = if is_marked {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            let (badge, badge_style) = risk_badge(report.risk);
            let fmt = format!("{:<4}", truncate_str(&report.format.to_string(), 4));
            let rel = truncate_middle(&display_rel_path(&report.path, &app.root), max_path_len);
            let removable = report.removable_count();
            let count_str = if report.error.is_some() {
                " ERR".to_string()
            } else if removable > 0 {
                format!(" ({removable})")
            } else {
                String::new()
            };
            let count_style = if report.error.is_some() {
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            } else if removable > 0 {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            let line = Line::from(vec![
                Span::styled(check, check_style),
                Span::raw(" "),
                Span::styled(badge, badge_style),
                Span::raw(" "),
                Span::styled(fmt, Style::default().fg(Color::Blue)),
                Span::raw(" "),
                Span::styled(rel, Style::default().fg(Color::White)),
                Span::styled(count_str, count_style),
            ]);
            Some(ListItem::new(line))
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(35, 50, 70))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    frame.render_stateful_widget(list, area, &mut app.list_state);
}

fn draw_inspector(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let is_focused = app.focus == FocusPane::Inspector;
    let focus_prefix = if is_focused { "▸ " } else { "" };
    let border_style = if is_focused {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let Some(report) = app.selected_report().cloned() else {
        app.detail_selected_idx = 0;
        app.detail_state.select(None);
        let block = Block::default()
            .title(format!(" {focus_prefix}Metadata Inspector & Diff Preview "))
            .borders(Borders::ALL)
            .border_style(border_style);
        let empty = Paragraph::new("Select a file to inspect its metadata.")
            .style(Style::default().fg(Color::DarkGray))
            .block(block);
        frame.render_widget(empty, area);
        return;
    };

    let total_entries = report.entries.len();
    if total_entries == 0 {
        app.detail_selected_idx = 0;
        app.detail_state.select(None);
    } else {
        app.detail_selected_idx = app.detail_selected_idx.min(total_entries - 1);
        app.detail_state.select(Some(app.detail_selected_idx));
    }

    let title = if total_entries > 0 {
        let hint = if is_focused {
            " • Space:keep/remove"
        } else {
            ""
        };
        format!(
            " {focus_prefix}Metadata Inspector & Diff Preview [{}/{}]{hint} ",
            app.detail_selected_idx + 1,
            total_entries
        )
    } else {
        format!(" {focus_prefix}Metadata Inspector & Diff Preview ")
    };

    let outer_block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(border_style);
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);

    let mut header_lines: Vec<Line<'_>> = Vec::new();
    let rel_path = display_rel_path(&report.path, &app.root);

    header_lines.push(Line::from(vec![
        Span::styled(
            "File:   ",
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(rel_path, Style::default().fg(Color::White)),
    ]));

    let (badge, badge_style) = risk_badge(report.risk);
    header_lines.push(Line::from(vec![
        Span::styled(
            "Info:   ",
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            report.format.to_string(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  "),
        Span::styled(
            format_size(report.size_bytes),
            Style::default().fg(Color::White),
        ),
        Span::raw("  |  "),
        Span::styled(badge, badge_style),
        Span::raw(format!(
            "  |  {total_entries} entries ({} will be removed)",
            report.removable_count()
        )),
    ]));

    if let Some(err) = &report.error {
        header_lines.push(Line::from(vec![
            Span::styled(
                "Error:  ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::styled(err.clone(), Style::default().fg(Color::Red)),
        ]));
    }

    for warning in &report.warnings {
        header_lines.push(Line::from(vec![
            Span::styled(
                "⚠ Warn: ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(warning.clone(), Style::default().fg(Color::Yellow)),
        ]));
    }

    header_lines.push(Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(Color::DarkGray),
    )));

    let header_height = (header_lines.len() as u16).min(inner.height.saturating_sub(1));
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header_height), Constraint::Min(1)])
        .split(inner);

    let header_para = Paragraph::new(header_lines).wrap(Wrap { trim: false });
    frame.render_widget(header_para, sections[0]);

    if report.entries.is_empty() && report.error.is_none() {
        let clean_msg = Paragraph::new(Line::from(Span::styled(
            "No sensitive metadata detected (Clean)",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )));
        frame.render_widget(clean_msg, sections[1]);
        return;
    }

    let items: Vec<ListItem<'_>> = report
        .entries
        .iter()
        .map(|entry| {
            let (prefix, prefix_style) = if entry.will_remove {
                (
                    "- ",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )
            } else {
                ("= ", Style::default().fg(Color::Cyan))
            };

            let (r_tag, r_style) = match entry.risk {
                RiskLevel::High => (
                    "HIGH",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ),
                RiskLevel::Medium => ("MED ", Style::default().fg(Color::Yellow)),
                RiskLevel::Low => ("LOW ", Style::default().fg(Color::Blue)),
                RiskLevel::Clean => ("CLN ", Style::default().fg(Color::Green)),
            };

            let value_color = if entry.will_remove {
                Color::White
            } else {
                Color::DarkGray
            };

            let value_display = sanitize_and_truncate(&entry.value, 96);

            ListItem::new(Line::from(vec![
                Span::styled(prefix, prefix_style),
                Span::styled(r_tag, r_style),
                Span::raw(" "),
                Span::styled(
                    format!("[{}] ", entry.category),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("{}: ", entry.key),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(value_display, Style::default().fg(value_color)),
            ]))
        })
        .collect();

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(35, 50, 70))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    frame.render_stateful_widget(list, sections[1], &mut app.detail_state);

    if total_entries > sections[1].height as usize {
        let mut scrollbar_state =
            ScrollbarState::new(total_entries).position(app.detail_selected_idx);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(Some("↑"))
            .end_symbol(Some("↓"));
        frame.render_stateful_widget(scrollbar, sections[1], &mut scrollbar_state);
    }
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let top_line = if app.input_mode == InputMode::Filter {
        Line::from(vec![
            Span::styled(
                " / Filter: ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(app.filter_query.as_str(), Style::default().fg(Color::White)),
            Span::styled("_", Style::default().fg(Color::Yellow)),
            Span::styled(
                "   (Enter:Apply  Esc:Clear)",
                Style::default().fg(Color::DarkGray),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                " Status: ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                app.status_message.as_str(),
                Style::default().fg(Color::White),
            ),
        ])
    };

    let help_line = Line::from(vec![
        Span::styled(
            " h/l",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Pane  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "j/k",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Move/Scroll  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "p",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Path  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "Space",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if app.focus == FocusPane::Inspector {
                ":keep/remove  "
            } else {
                ":mark  "
            },
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            "a",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Risky  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "c",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Clean  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "m",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Mode  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "o",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Orient  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "f",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":FilterRisk  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "/",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Search  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "r",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Rescan  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "q",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Quit", Style::default().fg(Color::DarkGray)),
    ]);

    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray));
    let footer = Paragraph::new(vec![top_line, help_line]).block(block);
    frame.render_widget(footer, area);
}

fn draw_path_modal(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let modal_height = area.height.saturating_sub(4).clamp(10, 20);
    let popup_area = centered_rect(72, modal_height, area);
    frame.render_widget(Clear, popup_area);

    let count = app.path_suggestions.len();
    let title = format!(" Change Path ({count} match(es)) ");
    let outer_block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    let inner = outer_block.inner(popup_area);
    frame.render_widget(outer_block, popup_area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let max_display = sections[0].width.saturating_sub(5) as usize;
    let shown_input = if app.path_input.chars().count() > max_display && max_display > 3 {
        let skip = app.path_input.chars().count() - (max_display - 1);
        format!("…{}", app.path_input.chars().skip(skip).collect::<String>())
    } else {
        app.path_input.clone()
    };

    let input_para = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                " > ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                shown_input,
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("_", Style::default().fg(Color::Yellow)),
        ]),
        Line::from(Span::styled(
            " Type to filter paths live (supports ~)",
            Style::default().fg(Color::DarkGray),
        )),
    ]);
    frame.render_widget(input_para, sections[0]);

    let sep = Paragraph::new(Line::from(Span::styled(
        "─".repeat(sections[1].width as usize),
        Style::default().fg(Color::DarkGray),
    )));
    frame.render_widget(sep, sections[1]);

    if app.path_suggestions.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No matching directories or files",
            Style::default().fg(Color::DarkGray),
        )));
        frame.render_widget(empty, sections[2]);
    } else {
        let items: Vec<ListItem<'_>> = app
            .path_suggestions
            .iter()
            .map(|s| {
                if s.is_dir {
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            "[DIR] ",
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            s.display.as_str(),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]))
                } else {
                    ListItem::new(Line::from(vec![
                        Span::styled("      ", Style::default().fg(Color::DarkGray)),
                        Span::styled(s.display.as_str(), Style::default().fg(Color::White)),
                    ]))
                }
            })
            .collect();

        let list = List::new(items)
            .highlight_style(
                Style::default()
                    .bg(Color::Rgb(35, 50, 70))
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, sections[2], &mut app.path_suggestion_state);

        if count > sections[2].height as usize {
            let mut sb_state = ScrollbarState::new(count).position(app.path_suggestion_idx);
            let sb = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"));
            frame.render_stateful_widget(sb, sections[2], &mut sb_state);
        }
    }

    let hint = Paragraph::new(Line::from(vec![
        Span::styled(
            " [Tab]",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Complete  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "[↑/↓]",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Select  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "[Enter]",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Open  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "[Ctrl+u]",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Clear  ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            "[Esc]",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(":Cancel", Style::default().fg(Color::DarkGray)),
    ]));
    frame.render_widget(hint, sections[3]);
}

fn compute_path_suggestions(raw_input: &str) -> Vec<PathSuggestion> {
    let trimmed = raw_input.trim();
    let (base_display, dir_to_read, prefix) = if trimmed.is_empty() {
        (String::new(), PathBuf::from("."), String::new())
    } else if trimmed == "~" {
        ("~/".to_string(), expand_tilde("~"), String::new())
    } else if trimmed.ends_with('/') {
        let dir = expand_tilde(trimmed);
        (trimmed.to_string(), dir, String::new())
    } else if let Some(slash_pos) = trimmed.rfind('/') {
        let dir_part = &trimmed[..=slash_pos];
        let name_part = &trimmed[slash_pos + 1..];
        let dir = expand_tilde(dir_part);
        (dir_part.to_string(), dir, name_part.to_string())
    } else {
        (String::new(), PathBuf::from("."), trimmed.to_string())
    };

    let Ok(read_dir) = std::fs::read_dir(&dir_to_read) else {
        return Vec::new();
    };

    let prefix_lower = prefix.to_ascii_lowercase();
    let show_hidden = prefix.starts_with('.');

    let mut suggestions: Vec<PathSuggestion> = read_dir
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                return None;
            }
            if !prefix_lower.is_empty() && !name.to_ascii_lowercase().starts_with(&prefix_lower) {
                return None;
            }
            let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            let display = if is_dir {
                format!("{name}/")
            } else {
                name.clone()
            };
            let full_input = format!("{base_display}{display}");
            Some(PathSuggestion {
                display,
                full_input,
                is_dir,
            })
        })
        .collect();

    suggestions.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.display
                .to_ascii_lowercase()
                .cmp(&b.display.to_ascii_lowercase())
        })
    });
    suggestions.truncate(80);
    suggestions
}

fn expand_tilde(input: &str) -> PathBuf {
    if input == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = input.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(input)
}

fn draw_confirm_modal(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let target_indices = app.clean_target_indices();
    let target_count = target_indices.len();
    let mut total_remove = 0usize;
    let mut total_keep = 0usize;
    for idx in &target_indices {
        if let Some(report) = app.reports.get(*idx) {
            for entry in &report.entries {
                if entry.will_remove {
                    total_remove += 1;
                } else {
                    total_keep += 1;
                }
            }
        }
    }
    let modal_height = if total_keep > 0 { 11 } else { 10 };
    let popup_area = centered_rect(58, modal_height, area);
    frame.render_widget(Clear, popup_area);

    let (mode_line, border_color) = match app.clean_mode {
        CleanMode::SafeCopy => (
            Line::from(vec![
                Span::raw("Mode: "),
                Span::styled(
                    "Safe Copy (-> ./metastrip_clean)",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Color::Green,
        ),
        CleanMode::InPlace => (
            Line::from(vec![
                Span::raw("Mode: "),
                Span::styled(
                    "IN-PLACE OVERWRITE (originals will be modified!)",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ),
            ]),
            Color::Red,
        ),
    };

    let orient_str = if app.keep_orientation {
        "Keep EXIF Orientation"
    } else {
        "Strip EXIF Orientation"
    };

    let mut lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw("Clean "),
            Span::styled(
                format!("{target_count} file(s)"),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(if app.marked.is_empty() {
                " (selected file)?"
            } else {
                " (marked files)?"
            }),
        ]),
        Line::from(""),
        mode_line,
        Line::from(Span::styled(
            format!("Options: {orient_str}"),
            Style::default().fg(Color::Cyan),
        )),
    ];

    if total_keep > 0 {
        lines.push(Line::from(vec![
            Span::raw("Fields: "),
            Span::styled(
                format!("{total_remove} to remove"),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(", "),
            Span::styled(
                format!("{total_keep} kept"),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    lines.extend([
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "[y] Confirm",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("   /   "),
            Span::styled(
                "[n/Esc] Cancel",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ]);

    let modal = Paragraph::new(lines)
        .alignment(ratatui::layout::Alignment::Center)
        .block(
            Block::default()
                .title(" Confirm Clean ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color)),
        );
    frame.render_widget(modal, popup_area);
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let clamped_height = height.min(area.height);
    let vertical_margin = area.height.saturating_sub(clamped_height) / 2;
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(vertical_margin),
            Constraint::Length(clamped_height),
            Constraint::Min(0),
        ])
        .split(area);

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1]);

    horizontal[1]
}

fn risk_badge(risk: RiskLevel) -> (&'static str, Style) {
    match risk {
        RiskLevel::High => (
            "[HIGH]",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        RiskLevel::Medium => (
            "[MED ]",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        RiskLevel::Low => ("[LOW ]", Style::default().fg(Color::Blue)),
        RiskLevel::Clean => ("[CLN ]", Style::default().fg(Color::Green)),
    }
}

fn display_rel_path(path: &Path, root: &Path) -> String {
    if root.is_dir() {
        if let Ok(rel) = path.strip_prefix(root) {
            let s = rel.display().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    } else if path == root {
        if let Some(name) = path.file_name() {
            return name.to_string_lossy().to_string();
        }
    }
    path.display().to_string()
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = s.chars().count();
    if char_count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn truncate_middle(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 5 {
        return chars.into_iter().take(max_chars).collect();
    }
    let head_len = (max_chars - 3) / 2;
    let tail_len = max_chars - 3 - head_len;
    let mut out = String::with_capacity(max_chars);
    for ch in &chars[..head_len] {
        out.push(*ch);
    }
    out.push_str("...");
    for ch in &chars[chars.len() - tail_len..] {
        out.push(*ch);
    }
    out
}

fn sanitize_and_truncate(s: &str, max_chars: usize) -> String {
    let sanitized: String = s
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else if c.is_control() {
                '.'
            } else {
                c
            }
        })
        .collect();
    truncate_str(&sanitized, max_chars)
}
