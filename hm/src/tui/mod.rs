//! `hm tui`, the Belay window: the queue, a chat with Claude and the evidence for the selected
//! entry, in one terminal window. A prototype.
//!
//! The state (`App`) and its key handling are pure, so tests drive them
//! without a terminal; `run` adds the terminal, the queue poll and the chat
//! process.

pub mod actions;
pub mod belay;
pub mod chat;
pub mod dispatch;
pub mod graph;
pub mod graph_layout;
pub mod graph_row;
pub mod graph_trace;
pub mod history;
pub mod launch;
pub mod view;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::plan_run;
use crate::queue::{Queue, QueuedPlan, QueuedTask};

/// What the keys do now. It is always shown in the footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Single keys act on the window.
    Normal,
    /// Keys go to the chat input.
    Write,
    /// Keys go to the find text of the tab: Belay only.
    Find,
    /// Typing the plan id approves that plan; every other key is off.
    Confirm {
        plan: String,
        typed: String,
        shown: Shown,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Queue,
    Chat,
    Evidence,
}

/// One selectable line of the queue pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// An index into `Queue::needs_you`.
    Need(usize),
    /// A running task: indices of the plan and of the task in it.
    Task(usize, usize),
    /// An index into `Queue::planning`.
    Planning(usize),
    /// An index into `Queue::plans`.
    Plan(usize),
}

/// The four groups of the queue pane, in the order they are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    NeedsYou,
    Running,
    Planning,
    Plans,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::NeedsYou => "NEEDS YOU",
            Section::Running => "RUNNING",
            Section::Planning => "PLANNING",
            Section::Plans => "PLANS",
        }
    }
}

/// One line of the chat pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatLine {
    You(String),
    Claude(String),
    Tool(String),
    Refused(String),
    Error(String),
}

/// What the event loop must do after a key: the state cannot do it itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Quit,
    /// Send this text to Claude.
    Send(String),
    /// Stop Claude's turn.
    Interrupt,
    /// Load the transcript or the plan preview of the selected entry.
    LoadDetail,
    /// Approve this plan; the person typed its id.
    Approve(Shown),
    /// Gather the queue now.
    Refresh,
    /// Read what the action would do, for its confirmation.
    Prepare(actions::Action),
    /// Run the confirmed action.
    Act(actions::Prepared),
    /// Open this pull request.
    Open(String),
}

/// The plan preview a person read, with the hashes it carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub plan: String,
    pub plan_hash: String,
    pub config_hash: String,
    pub destination_hash: String,
}

/// Where Belay shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Dispatch,
    /// The finished plans.
    History,
    /// The detail of the plan with this id.
    Plan(String),
    /// The detail of the planner run with this id.
    Planning(String),
}

/// A read of a transcript or plan preview that has been asked for and not yet
/// answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The number of the request; only the newest is answered.
    pub seq: u64,
    /// The screen that asked.
    pub screen: Screen,
    /// The plan whose preview this is, when it is one.
    pub plan: Option<String>,
}

/// One screen of the stack, with what is selected on it and how far it is
/// scrolled: `scroll` is the first body line drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dest {
    pub screen: Screen,
    pub selected: Option<dispatch::Item>,
    pub scroll: usize,
    /// On a plan: whether the selected task is traced through the graph.
    pub trace: bool,
    /// On History: the first plan of the page, settled when it is drawn or a
    /// key is handled on it.
    pub top: std::cell::RefCell<Option<dispatch::Item>>,
    /// On History: the selection as the last draw resolved it, taken into
    /// `selected` by the next key or refresh handled on it.
    /// `Some(None)` is a draw that found no row to select.
    pub picked: std::cell::RefCell<Option<Option<dispatch::Item>>>,
}

impl Dest {
    pub fn new(screen: Screen, selected: Option<dispatch::Item>) -> Self {
        Dest {
            screen,
            selected,
            scroll: 0,
            trace: false,
            top: Default::default(),
            picked: Default::default(),
        }
    }

    /// The selection of History as drawn last, else as stored.
    pub fn chosen(&self) -> Option<dispatch::Item> {
        match &*self.picked.borrow() {
            Some(p) => p.clone(),
            None => self.selected.clone(),
        }
    }

    /// Store the selection a draw resolved, an empty one included.
    pub fn adopt(&mut self) {
        if let Some(s) = self.picked.get_mut().take() {
            self.selected = s;
        }
    }
}

pub struct App {
    /// The screens of Belay; a tab, Dispatch or History, is at the bottom.
    pub stack: Vec<Dest>,
    /// The other tab as it was left, with its selection and scroll.
    pub parked: Option<Dest>,
    /// The find text of Dispatch and of History.
    pub find_dispatch: String,
    pub find_history: String,
    /// The planned paths of finished plans, by plan id, as far as loaded.
    pub paths: std::collections::HashMap<String, Vec<String>>,
    /// Whether the thread that loads planned paths is running.
    pub paths_loading: bool,
    /// History was shown since the paths were last asked for.
    paths_wanted: bool,
    /// Plans that finished in a refresh while History was shown and have no
    /// paths yet.
    paths_new: Vec<String>,
    /// The ids asked for since History was last shown.
    paths_asked: std::collections::HashSet<String>,
    /// The height of the body at the last draw; 0 before the first.
    pub body_height: std::cell::Cell<usize>,
    /// The width of the body at the last draw; 0 before the first.
    pub body_width: std::cell::Cell<usize>,
    /// The width of the classic chat log, as last drawn.
    pub chat_width: std::cell::Cell<usize>,
    /// The number of the last read asked for in Belay.
    pub read_seq: u64,
    /// The read Belay waits for, if any.
    pub reading: Option<Pending>,
    pub repo_name: String,
    pub queue: Queue,
    pub queue_error: Option<String>,
    /// Whether a queue has been read yet.
    pub loaded: bool,
    pub mode: Mode,
    pub focus: Focus,
    /// The index of the selected row in `rows()`.
    pub selected: usize,
    pub chat: Vec<ChatLine>,
    pub input: String,
    pub chat_busy: bool,
    pub session: Option<String>,
    /// Text loaded for the selected entry with enter, and what it is.
    pub detail: Option<(String, String)>,
    pub evidence_scroll: u16,
    pub chat_scroll: u16,
    /// The result of the last action, shown above the footer.
    pub notice: Option<String>,
    pub shown: Option<Shown>,
    pub help: bool,
    /// Whether the terminal takes 24-bit colour; without it the accent is
    /// drawn in reverse video.
    pub true_color: bool,
    /// While the launch screen shows: how far its animation has run, 0 to 1
    /// and beyond.
    pub launch: Option<f32>,
    /// Whether the launch screen shows the fall and not the climb.
    pub fall: bool,
    /// Whether the earlier layout of queue, chat and evidence shows.
    pub classic: bool,
    /// The overlay of actions in Belay, when one is open.
    pub act: Option<belay::Act>,
    /// The notice is the outcome of an action: a refresh does not replace it.
    pub kept: bool,
}

impl App {
    pub fn new(repo_name: impl Into<String>) -> Self {
        App {
            stack: vec![Dest::new(Screen::Dispatch, None)],
            parked: None,
            find_dispatch: String::new(),
            find_history: String::new(),
            paths: Default::default(),
            paths_loading: false,
            paths_wanted: false,
            paths_new: Vec::new(),
            paths_asked: Default::default(),
            body_height: std::cell::Cell::new(0),
            body_width: std::cell::Cell::new(0),
            chat_width: std::cell::Cell::new(0),
            read_seq: 0,
            reading: None,
            repo_name: repo_name.into(),
            queue: Queue::default(),
            queue_error: None,
            loaded: false,
            mode: Mode::Normal,
            focus: Focus::Queue,
            selected: 0,
            chat: Vec::new(),
            input: String::new(),
            chat_busy: false,
            session: None,
            detail: None,
            evidence_scroll: 0,
            chat_scroll: 0,
            notice: None,
            shown: None,
            help: false,
            true_color: true,
            launch: None,
            fall: false,
            classic: false,
            act: None,
            kept: false,
        }
    }

    /// The rows of the queue pane with the section each belongs to.
    pub fn rows(&self) -> Vec<(Section, Row)> {
        let q = &self.queue;
        let mut rows = Vec::new();
        for i in 0..q.needs_you.len() {
            rows.push((Section::NeedsYou, Row::Need(i)));
        }
        for (pi, p) in q.plans.iter().enumerate() {
            for (ti, t) in p.tasks.iter().enumerate() {
                if is_running(t) {
                    rows.push((Section::Running, Row::Task(pi, ti)));
                }
            }
        }
        for i in 0..q.planning.len() {
            rows.push((Section::Planning, Row::Planning(i)));
        }
        for (i, p) in q.plans.iter().enumerate() {
            if !p.finished {
                rows.push((Section::Plans, Row::Plan(i)));
            }
        }
        rows
    }

    pub fn selected_row(&self) -> Option<Row> {
        self.rows().get(self.selected).map(|(_, r)| r.clone())
    }

    /// The plan the selected row belongs to.
    pub fn selected_plan(&self) -> Option<&QueuedPlan> {
        if !self.classic {
            return belay::selected_plan(self);
        }
        let q = &self.queue;
        match self.selected_row()? {
            Row::Need(i) => {
                let id = &q.needs_you.get(i)?.plan;
                q.plans.iter().find(|p| &p.id == id)
            }
            Row::Task(pi, _) | Row::Plan(pi) => q.plans.get(pi),
            Row::Planning(_) => None,
        }
    }

    /// The id of the plan that `hm plan approve` would be offered for, when
    /// the selected row is one.
    pub fn approvable(&self) -> Option<String> {
        let on_plan = matches!(self.stack.last(), Some(d) if matches!(d.screen, Screen::Plan(_)));
        if !self.classic && !on_plan {
            return None;
        }
        let plan = self.selected_plan()?;
        plan.actions.contains(&"approve").then(|| plan.id.clone())
    }

    /// The folder `hm peek` reads for the selected row, when it has one.
    pub fn peek_dir(&self) -> Option<PathBuf> {
        if !self.classic {
            return belay::peek_dir(self);
        }
        let q = &self.queue;
        match self.selected_row()? {
            Row::Task(pi, ti) => q.plans.get(pi)?.tasks.get(ti)?.run_dir.clone(),
            Row::Need(i) => {
                let n = q.needs_you.get(i)?;
                n.run_dir.clone().or_else(|| {
                    let plan = q.plans.iter().find(|p| p.id == n.plan)?;
                    let key = n.key.as_ref()?;
                    plan.tasks.iter().find(|t| &t.key == key)?.run_dir.clone()
                })
            }
            Row::Plan(pi) => q.plans.get(pi)?.review_dir.clone(),
            Row::Planning(_) => None,
        }
        .map(PathBuf::from)
    }

    /// Replace the queue, keeping the selection on the same entry when it is
    /// still listed.
    pub fn set_queue(&mut self, queue: Queue) {
        if !self.classic {
            if self.loaded
                && self.stack.last().map(|d| &d.screen) == Some(&Screen::History)
                && !self.paths_loading
            {
                for id in history::unloaded(&queue, &self.paths) {
                    let was_done = self.queue.plans.iter().any(|p| p.id == id && p.finished);
                    if !was_done && !self.paths_new.contains(&id) {
                        self.paths_new.push(id);
                    }
                }
            } else {
                self.paths_new.clear();
            }
            belay::reselect(self, &queue);
            self.queue = queue;
            self.queue_error = None;
            self.loaded = true;
            return;
        }
        let before = self.selected_row().map(|r| self.row_id(&r));
        self.queue = queue;
        self.queue_error = None;
        self.loaded = true;
        let rows = self.rows();
        let kept = before.and_then(|id| rows.iter().position(|(_, r)| self.row_id(r) == id));
        match kept {
            Some(i) => self.selected = i,
            None => {
                self.selected = self.selected.min(rows.len().saturating_sub(1));
                self.detail = None;
                self.shown = None;
                self.evidence_scroll = 0;
            }
        }
    }

    /// A name for a row that survives a new queue.
    fn row_id(&self, row: &Row) -> String {
        let q = &self.queue;
        match row {
            Row::Need(i) => q.needs_you.get(*i).map(|n| format!("need:{}", n.id)),
            Row::Task(pi, ti) => q.plans.get(*pi).and_then(|p| {
                let t = p.tasks.get(*ti)?;
                Some(format!("task:{}:{}", p.id, t.key))
            }),
            Row::Planning(i) => q.planning.get(*i).map(|r| format!("planning:{}", r.id)),
            Row::Plan(i) => q.plans.get(*i).map(|p| format!("plan:{}", p.id)),
        }
        .unwrap_or_default()
    }

    fn select(&mut self, to: usize) {
        if to != self.selected {
            self.selected = to;
            self.detail = None;
            self.shown = None;
            self.evidence_scroll = 0;
        }
    }

    /// Move the selection in the queue by one row.
    fn move_selection(&mut self, down: bool) {
        let last = self.rows().len().saturating_sub(1);
        let to = if down {
            (self.selected + 1).min(last)
        } else {
            self.selected.saturating_sub(1)
        };
        self.select(to);
    }

    /// Scroll the chat when it has the focus, else the evidence.
    fn scroll_pane(&mut self, down: bool, by: u16) {
        if self.focus == Focus::Chat {
            // The chat is drawn from its end: scrolling up shows older lines.
            self.chat_scroll = if down {
                self.chat_scroll.saturating_sub(by)
            } else {
                self.chat_scroll.saturating_add(by)
            };
        } else if down {
            self.evidence_scroll = self.evidence_scroll.saturating_add(by);
        } else {
            self.evidence_scroll = self.evidence_scroll.saturating_sub(by);
        }
    }

    /// The selected entry as plain text, for Claude.
    pub fn context(&self) -> String {
        if !self.classic {
            return belay::context(self);
        }
        let Some(row) = self.selected_row() else {
            return "Nothing is selected.".into();
        };
        let (head, sub) = view::row_text(self, &row);
        let mut out = format!("{head}\n{sub}\n");
        for line in view::evidence_lines(self, 100) {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            out.push_str(text.trim_end());
            out.push('\n');
        }
        out.chars().take(6000).collect()
    }

    /// Move the launch screen on to `progress`. It ends once the animation
    /// is over and the queue has been read, or could not be.
    pub fn tick_launch(&mut self, progress: f32) {
        if let Some(at) = self.launch {
            let progress = progress.max(at);
            let ready = self.loaded || self.queue_error.is_some();
            self.launch = (progress < 1.0 || !ready).then_some(progress);
        }
    }

    /// Apply one key press. The effect, if any, is the caller's to carry out.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Effect> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(Effect::Quit);
        }
        if self.launch.is_some() {
            // Escape and enter end the animation, never the read of the queue.
            return match key.code {
                KeyCode::Char('q') => Some(Effect::Quit),
                KeyCode::Esc | KeyCode::Enter => {
                    self.tick_launch(1.0);
                    None
                }
                _ => None,
            };
        }
        // Typing the plan id is the same in both layouts.
        if !self.classic && !matches!(self.mode, Mode::Confirm { .. }) {
            return belay::on_key(self, key);
        }
        match &mut self.mode {
            Mode::Confirm { plan, typed, shown } => {
                match key.code {
                    KeyCode::Esc => self.mode = Mode::Normal,
                    KeyCode::Backspace => {
                        typed.pop();
                    }
                    KeyCode::Char(c) => typed.push(c),
                    KeyCode::Enter if typed == plan => {
                        let shown = shown.clone();
                        self.mode = Mode::Normal;
                        return Some(Effect::Approve(shown));
                    }
                    _ => {}
                }
                None
            }
            Mode::Write => {
                match key.code {
                    KeyCode::Esc => self.mode = Mode::Normal,
                    KeyCode::Backspace => {
                        self.input.pop();
                    }
                    KeyCode::Char(c) => self.input.push(c),
                    KeyCode::Enter if !self.chat_busy && !self.input.trim().is_empty() => {
                        let text = std::mem::take(&mut self.input);
                        self.chat.push(ChatLine::You(text.clone()));
                        self.chat_busy = true;
                        self.chat_scroll = 0;
                        return Some(Effect::Send(text));
                    }
                    _ => {}
                }
                None
            }
            // Only Belay enters it.
            Mode::Find => None,
            Mode::Normal => self.on_normal_key(key.code),
        }
    }

    /// The ids of finished plans whose paths `run` should load now, when
    /// History was shown since the last ask and no load is running; marks the
    /// load as running. A refresh on History also asks for the plans that
    /// finished in it and are not loaded, once per show, when no load runs.
    pub fn take_paths_request(&mut self) -> Vec<String> {
        let new = std::mem::take(&mut self.paths_new);
        if !self.loaded {
            // A show of History nothing has answered yet lapses when the tab
            // is left.
            self.paths_wanted &= self.stack[0].screen == Screen::History;
            return Vec::new();
        }
        if !std::mem::take(&mut self.paths_wanted) || self.paths_loading {
            // A show while a load runs is spent; failed reads wait for the
            // next show.
            if self.paths_loading || self.stack.last().map(|d| &d.screen) != Some(&Screen::History)
            {
                return Vec::new();
            }
            let ids: Vec<String> = new
                .into_iter()
                .filter(|id| !self.paths.contains_key(id) && !self.paths_asked.contains(id))
                .collect();
            self.paths_loading = !ids.is_empty();
            self.paths_asked.extend(ids.iter().cloned());
            return ids;
        }
        let ids = history::unloaded(&self.queue, &self.paths);
        self.paths_asked = ids.iter().cloned().collect();
        self.paths_loading = !ids.is_empty();
        ids
    }

    /// The paths of plan `id` were read.
    pub fn on_paths(&mut self, id: String, paths: Vec<String>) {
        self.paths.insert(id, paths);
    }

    /// The thread that loads paths has ended.
    pub fn on_paths_done(&mut self) {
        self.paths_loading = false;
    }

    fn on_normal_key(&mut self, code: KeyCode) -> Option<Effect> {
        if self.help {
            self.help = false;
            return None;
        }
        self.notice = None;
        match code {
            KeyCode::Char('q') => return Some(Effect::Quit),
            KeyCode::Char('?') => self.help = true,
            // These move the queue whichever pane has the focus.
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(true),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(false),
            KeyCode::Char('g') => self.select(0),
            KeyCode::Char('G') => self.select(self.rows().len().saturating_sub(1)),
            KeyCode::Char('J') => self.scroll_pane(true, 1),
            KeyCode::Char('K') => self.scroll_pane(false, 1),
            KeyCode::PageDown => self.scroll_pane(true, 10),
            KeyCode::PageUp => self.scroll_pane(false, 10),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Queue => Focus::Chat,
                    Focus::Chat => Focus::Evidence,
                    Focus::Evidence => Focus::Queue,
                }
            }
            KeyCode::Char('i') => {
                self.focus = Focus::Chat;
                self.mode = Mode::Write;
            }
            KeyCode::Enter => return Some(Effect::LoadDetail),
            KeyCode::Char('r') => return Some(Effect::Refresh),
            KeyCode::Esc if self.chat_busy => return Some(Effect::Interrupt),
            KeyCode::Char('A') => self.begin_approval(),
            _ => {}
        }
        None
    }

    /// A: ask for the plan id, if the person read what approving the plan
    /// approves; else say what to do first.
    fn begin_approval(&mut self) {
        match self.approvable() {
            Some(plan) => match self.shown.clone().filter(|s| s.plan == plan) {
                Some(shown) => {
                    self.mode = Mode::Confirm {
                        plan,
                        typed: String::new(),
                        shown,
                    }
                }
                None => {
                    self.notice = Some(format!(
                        "Read what approving {plan} approves first: press enter, then A."
                    ))
                }
            },
            None => self.notice = Some("The selected entry has no plan to approve.".into()),
        }
    }

    /// The answer to a read Belay asked for. It is shown only if it is the
    /// newest request and the screen that asked is still on top.
    pub fn on_read(&mut self, seq: u64, result: Result<(String, String), String>) {
        let on_top =
            |app: &App, p: &Pending| app.stack.last().is_some_and(|d| d.screen == p.screen);
        let Some(pending) = self.reading.take_if(|p| p.seq == seq) else {
            return;
        };
        if !on_top(self, &pending) {
            return;
        }
        match result {
            Ok((what, text)) => {
                self.shown = pending.plan.and_then(|id| shown_in(&text, id));
                self.detail = Some((what, text));
                self.evidence_scroll = 0;
            }
            Err(e) => {
                self.notice = Some(format!("Could not be read: {}", crate::notes::one_line(&e)));
            }
        }
    }

    /// Apply one event of Claude's turn.
    pub fn on_chat(&mut self, ev: chat::ChatEvent) {
        // A chat scrolled back keeps showing the same lines as text arrives.
        let w = if self.classic {
            self.chat_width.get()
        } else {
            belay::chat_text_width(self)
        };
        if self.chat_scroll > 0 && w > 0 {
            let before = view::chat_lines(self, w).len() as i64;
            self.apply_chat(ev);
            let after = view::chat_lines(self, w).len() as i64;
            let to = (self.chat_scroll as i64 + after - before).clamp(0, u16::MAX as i64);
            self.chat_scroll = to as u16;
        } else {
            self.apply_chat(ev);
        }
    }

    fn apply_chat(&mut self, ev: chat::ChatEvent) {
        use chat::ChatEvent::*;
        match ev {
            Session(id) => self.session = Some(id),
            Text(t) => self.chat.push(ChatLine::Claude(t)),
            Tool(t) => self.chat.push(ChatLine::Tool(t)),
            Refused(t) => self.chat.push(ChatLine::Refused(t)),
            Error(t) => self.chat.push(ChatLine::Error(t)),
            Done => self.chat_busy = false,
        }
    }
}

/// Whether an agent is working on the task now.
pub fn is_running(t: &QueuedTask) -> bool {
    t.state == "running"
}

/// How a planner run stands, in a word.
pub fn planning_state(r: &plan_run::Listed) -> &'static str {
    match &r.state {
        plan_run::State::Running => "planner running",
        plan_run::State::Ended(plan_run::Ended::Questions(_)) => "planner asked a question",
        plan_run::State::Ended(plan_run::Ended::Failed { .. }) => "planner failed",
        plan_run::State::Ended(plan_run::Ended::Stored { .. }) => "plan stored",
    }
}

enum Msg {
    Queue(Result<Queue, String>),
    Chat(chat::ChatEvent),
    /// The answer to the read with this number.
    Read(u64, Result<(String, String), String>),
    /// The planned paths of a finished plan.
    Paths(String, Vec<String>),
    /// The thread that loads planned paths has read every plan it was given.
    PathsDone,
    /// What an action would do, or why it cannot be offered.
    Prepared(Result<actions::Prepared, String>),
    /// The outcome of an action.
    Acted(String),
    /// A line for the notice.
    Notice(String),
}

/// Run a confirmed action and say how it went. A started supervisor is not
/// started again; after another action, one that is needed is.
fn act(repo: &Path, run_root: Option<&Path>, p: &actions::Prepared) -> String {
    let supervise = p.action.kind == actions::Kind::Supervise;
    let done = if supervise {
        actions::repo::start_supervisor(repo).map(|_| String::new())
    } else {
        actions::run_hm(repo, &p.args)
    };
    let mut notice = match done {
        Err(e) => return e,
        Ok(out) => out
            .lines()
            .find(|l| !l.trim().is_empty())
            .map_or_else(|| format!("{}: done.", p.action.label), str::to_string),
    };
    let needed = crate::queue::gather(repo, run_root).is_ok_and(|q| q.supervisor_needed);
    if needed && !supervise {
        match actions::repo::start_supervisor(repo) {
            Ok(log) => notice.push_str(&format!(
                "; started hm work --watch (output in {})",
                log.display()
            )),
            Err(e) => notice.push_str(&format!(
                "; a supervisor is needed and could not be started: {e}"
            )),
        }
    }
    notice
}

/// Read the planned paths of each plan one after another. A read that fails
/// sends nothing, so the plan is tried again when History is next shown.
fn load_paths(repo: PathBuf, run_root: Option<PathBuf>, ids: Vec<String>, tx: Sender<Msg>) {
    for id in ids {
        if let Ok(s) = crate::plan_snapshot::read(&repo, &id, run_root.as_deref())
            && tx.send(Msg::Paths(id, history::planned_paths(&s))).is_err()
        {
            return;
        }
    }
    let _ = tx.send(Msg::PathsDone);
}

fn poll_queue(repo: PathBuf, run_root: Option<PathBuf>, tx: Sender<Msg>, wake: Receiver<()>) {
    loop {
        let q = crate::queue::gather(&repo, run_root.as_deref()).map_err(|e| format!("{e:#}"));
        if tx.send(Msg::Queue(q)).is_err() {
            return;
        }
        // Gather again after two seconds, or at once when asked to.
        if let Err(mpsc::RecvTimeoutError::Disconnected) = wake.recv_timeout(Duration::from_secs(2))
        {
            return;
        }
    }
}

/// What enter reads for the selected entry.
enum Load {
    Preview(String),
    Transcript(PathBuf),
    Nothing,
}

fn load_for(app: &App) -> Load {
    let preview = if app.classic {
        app.approvable()
    } else {
        belay::preview_plan(app)
    };
    if let Some(id) = preview {
        return Load::Preview(id);
    }
    app.peek_dir().map_or(Load::Nothing, Load::Transcript)
}

/// The transcript or plan preview asked for, with what it is.
fn read_load(load: &Load, repo: &Path) -> Result<(String, String)> {
    match load {
        Load::Preview(id) => {
            let preview = crate::approval::preview(repo, id)?;
            let text = serde_json::to_string_pretty(&preview)?;
            Ok((format!("what approving {id} approves"), text))
        }
        Load::Transcript(dir) => Ok(("transcript".into(), crate::peek::transcript(dir)?)),
        Load::Nothing => Ok((
            "detail".into(),
            "Nothing more is recorded for this entry.".into(),
        )),
    }
}

/// The transcript or plan preview of the selected entry, with what it is.
fn load_detail(app: &App, repo: &Path) -> Result<(String, String)> {
    read_load(&load_for(app), repo)
}

fn shown_in(text: &str, id: String) -> Option<Shown> {
    let preview: serde_json::Value = serde_json::from_str(text).ok()?;
    let hash = |name: &str| preview[name].as_str().map(str::to_owned);
    Some(Shown {
        plan: id,
        plan_hash: hash("plan_hash")?,
        config_hash: hash("config_hash")?,
        destination_hash: hash("destination_hash")?,
    })
}

/// Approve the plan as the person read it: the approval is refused if the
/// plan, the configuration or the destination changed since.
fn approve(repo: &Path, shown: &Shown) -> Result<String> {
    let expected = crate::approval::Expected {
        plan: Some(shown.plan_hash.clone()),
        config: Some(shown.config_hash.clone()),
        destination: Some(shown.destination_hash.clone()),
    };
    let done = crate::approval::approve_expecting(repo, &shown.plan, &expected)?;
    Ok(format!(
        "Approved plan {}: {} task(s).",
        shown.plan, done.tasks
    ))
}

/// Run the window until the person quits.
pub fn run(repo: &Path, run_root: Option<&Path>, classic: bool) -> Result<()> {
    let repo = std::fs::canonicalize(repo)?;
    let name = repo.file_name().map_or_else(
        || repo.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut app = App::new(name);
    app.classic = classic;
    app.true_color = std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit");

    let (tx, rx) = mpsc::channel();
    let (wake_tx, wake_rx) = mpsc::channel();
    {
        let (repo, run_root, tx) = (repo.clone(), run_root.map(Path::to_path_buf), tx.clone());
        std::thread::spawn(move || poll_queue(repo, run_root, tx, wake_rx));
    }
    let mut turn: Option<chat::Turn> = None;

    let mut terminal = ratatui::try_init()?;
    app.launch = Some(0.0);
    // One launch in ten shows the fall. The clock is chance enough for that.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    app.fall = (nanos / 1000).is_multiple_of(10);
    let started = std::time::Instant::now();
    let result = (|| -> Result<()> {
        loop {
            app.tick_launch(started.elapsed().as_millis() as f32 / launch::MILLIS as f32);
            terminal.draw(|f| view::draw(f, &app))?;
            let confirming = |a: &App| matches!(a.act, Some(belay::Act::Confirm { .. }));
            let was_confirming = confirming(&app);
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    Msg::Queue(Ok(q)) => app.set_queue(q),
                    Msg::Queue(Err(e)) => app.queue_error = Some(e),
                    Msg::Read(seq, result) => app.on_read(seq, result),
                    Msg::Paths(id, paths) => app.on_paths(id, paths),
                    Msg::PathsDone => app.on_paths_done(),
                    Msg::Prepared(r) => belay::on_prepared(&mut app, r),
                    Msg::Acted(n) => belay::on_acted(&mut app, n),
                    Msg::Notice(n) => app.notice = Some(n),
                    Msg::Chat(ev) => {
                        if ev == chat::ChatEvent::Done {
                            turn = None;
                        }
                        app.on_chat(ev)
                    }
                }
            }
            // A confirmation is drawn before any key can answer it.
            if confirming(&app) && !was_confirming {
                continue;
            }
            // One thread at a time reads the paths History can find by.
            let ids = app.take_paths_request();
            if !ids.is_empty() {
                let (repo, run_root, tx) =
                    (repo.clone(), run_root.map(Path::to_path_buf), tx.clone());
                std::thread::spawn(move || load_paths(repo, run_root, ids, tx));
            }
            // The launch screen is redrawn often enough to move smoothly.
            let wait = if app.launch.is_some() { 33 } else { 100 };
            if !event::poll(Duration::from_millis(wait))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match app.on_key(key) {
                Some(Effect::Quit) => return Ok(()),
                Some(Effect::Refresh) => {
                    let _ = wake_tx.send(());
                }
                Some(Effect::Send(text)) => {
                    let tx = tx.clone();
                    let sink = move |ev| {
                        let _ = tx.send(Msg::Chat(ev));
                    };
                    match chat::start(
                        &repo,
                        &text,
                        app.session.as_deref(),
                        &app.context(),
                        None,
                        !app.classic,
                        sink,
                    ) {
                        Ok(t) => turn = Some(t),
                        Err(e) => {
                            app.on_chat(chat::ChatEvent::Error(format!("{e:#}")));
                            app.on_chat(chat::ChatEvent::Done);
                        }
                    }
                }
                Some(Effect::Prepare(a)) => {
                    let (repo, tx) = (repo.clone(), tx.clone());
                    std::thread::spawn(move || {
                        let r = actions::prepare(&repo, &a, &|args| actions::run_hm(&repo, args));
                        let _ = tx.send(Msg::Prepared(r));
                    });
                }
                Some(Effect::Act(p)) => {
                    let (repo, run_root) = (repo.clone(), run_root.map(Path::to_path_buf));
                    let (tx, wake) = (tx.clone(), wake_tx.clone());
                    std::thread::spawn(move || {
                        let n = act(&repo, run_root.as_deref(), &p);
                        let _ = tx.send(Msg::Acted(n));
                        let _ = wake.send(());
                    });
                }
                Some(Effect::Open(url)) => {
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = actions::publish::open_url(&url) {
                            let _ = tx.send(Msg::Notice(e));
                        }
                    });
                }
                Some(Effect::Interrupt) => {
                    if let Some(t) = &mut turn {
                        t.interrupt();
                    }
                }
                Some(Effect::LoadDetail) if !app.classic => {
                    // Belay reads on a worker, so keys keep working meanwhile.
                    let (seq, load, tx, repo) =
                        (app.read_seq, load_for(&app), tx.clone(), repo.clone());
                    std::thread::spawn(move || {
                        let result = read_load(&load, &repo).map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Msg::Read(seq, result));
                    });
                }
                Some(Effect::LoadDetail) => {
                    let detail = load_detail(&app, &repo)
                        .unwrap_or_else(|e| ("could not be read".into(), format!("{e:#}")));
                    app.shown = app.approvable().and_then(|id| shown_in(&detail.1, id));
                    app.detail = Some(detail);
                    app.evidence_scroll = 0;
                    app.focus = Focus::Evidence;
                }
                Some(Effect::Approve(shown)) => {
                    app.notice = Some(approve(&repo, &shown).unwrap_or_else(|e| {
                        format!(
                            "Not approved: {}",
                            crate::notes::one_line(&format!("{e:#}"))
                        )
                    }));
                    let _ = wake_tx.send(());
                }
                None => {}
            }
        }
    })();
    ratatui::restore();
    if let Some(mut t) = turn {
        t.interrupt();
    }
    result
}
