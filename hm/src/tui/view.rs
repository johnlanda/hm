//! Drawing the window from the state. Nothing here reads a file or a clock.
//!
//! Colour: green, yellow and red are the terminal's own, so the window takes
//! the terminal's theme. Orange marks the pane in focus and the keys only a
//! person presses; where the terminal has no 24-bit colour those are drawn
//! in reverse video. Every state also carries a word or a mark, so nothing
//! is told by colour alone.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::{App, ChatLine, Focus, Mode, Row, Section, planning_state};
use crate::acceptance::{GateResult, ReviewResult, Status, Verdict};
use crate::notes::one_line;
use crate::plan_run;
use crate::queue::{Approval, Need, PlanReview, QueuedPlan, QueuedTask};

/// The window is drawn in three panes from this width; below it the
/// evidence pane is left out.
pub const WIDE: u16 = 110;

const QUEUE_WIDTH: u16 = 38;
const EVIDENCE_WIDTH: u16 = 46;

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}
fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}
fn ok() -> Style {
    Style::new().fg(Color::Green)
}
fn warn() -> Style {
    Style::new().fg(Color::Yellow)
}
fn bad() -> Style {
    Style::new().fg(Color::Red)
}
fn selected() -> Style {
    Style::new().add_modifier(Modifier::REVERSED)
}

const ORANGE: Color = Color::Rgb(0xff, 0x5b, 0x13);

/// The colour of focus.
fn accent(app: &App) -> Style {
    if app.true_color {
        Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)
    } else {
        bold()
    }
}

/// A key only a person presses, as a filled block.
pub(super) fn person_key(rgb: bool, key: &str) -> Span<'static> {
    let style = if rgb {
        Style::new().bg(ORANGE).fg(Color::Black)
    } else {
        selected()
    };
    Span::styled(format!("[{key}]"), style.add_modifier(Modifier::BOLD))
}

/// A key that changes nothing outside the window.
fn view_key(key: &str, label: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(format!("[{key}]"), bold()),
        Span::raw(format!(" {label}  ")),
    ]
}

/// Where to cut `word` so the piece is at most `width` cells: the end of the
/// longest prefix that fits, measured as a whole (a sequence can be narrower
/// than its start, so the scan runs a little past `width`). `None` when the
/// whole word fits.
fn cut_at(word: &str, width: usize) -> Option<usize> {
    let cells = |s: &str| Span::raw(s).width();
    let zero = |c: char| cells(c.encode_utf8(&mut [0; 4])) == 0;
    let mut cut = 0;
    for (i, c) in word.char_indices() {
        let end = i + c.len_utf8();
        match cells(&word[..end]) {
            w if w <= width => cut = end,
            w if w > 2 * width + 8 => break,
            _ => {}
        }
    }
    if cut == word.len() {
        return None;
    }
    // Marks stay with their base char: back up past them.
    if word[cut..].chars().next().is_some_and(zero) {
        let base = word[..cut].char_indices().rev().find(|&(_, c)| !zero(c));
        cut = base.map_or(0, |(i, _)| i);
    }
    if cut == 0 {
        // The first char alone is too wide: it keeps its marks.
        let next = word.char_indices().skip(1).find(|&(_, c)| !zero(c));
        cut = next.map_or(word.len(), |(i, _)| i);
    }
    Some(cut)
}

/// `text` in lines of at most `width` terminal cells, broken at spaces.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let cells = |s: &str| Span::raw(s).width();
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        let mut len = 0;
        let mut spent = false;
        for word in para.split(' ') {
            let mut word = word;
            let mut n = cells(word);
            spent = false;
            if len > 0 && len + 1 + n > width {
                out.push(std::mem::take(&mut line));
                len = 0;
            }
            // A word wider than a line is cut between chars.
            while n > width {
                let Some(cut) = cut_at(word, width) else {
                    n = cells(word);
                    break;
                };
                out.push(word[..cut].to_owned());
                word = &word[cut..];
                spent = word.is_empty();
                // The next scan finds out whether the rest still needs a cut.
                n = if spent { 0 } else { width + 1 };
            }
            if spent {
                continue;
            }
            if len > 0 {
                line.push(' ');
                len += 1;
            }
            line.push_str(word);
            len += n;
        }
        if !spent {
            out.push(line);
        }
    }
    out
}

fn pane<'a>(app: &App, title: &str, focus: bool) -> Block<'a> {
    let style = if focus { accent(app) } else { dim() };
    Block::bordered().border_style(style).title(Span::styled(
        format!(" {title} "),
        style.add_modifier(Modifier::BOLD),
    ))
}

pub fn draw(f: &mut Frame, app: &App) {
    if let Some(progress) = app.launch {
        return super::launch::draw(f, app, progress);
    }
    if !app.classic {
        return super::belay::draw(f, app);
    }
    let notice = app.notice.as_ref().or(app.queue_error.as_ref());
    let [header, body, note, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(u16::from(notice.is_some())),
        Constraint::Length(1),
    ])
    .areas(f.area());
    draw_header(f, app, header);
    if f.area().width >= WIDE {
        let [queue, chat, evidence] = Layout::horizontal([
            Constraint::Length(QUEUE_WIDTH),
            Constraint::Min(30),
            Constraint::Length(EVIDENCE_WIDTH),
        ])
        .areas(body);
        draw_queue(f, app, queue);
        draw_chat(f, app, chat);
        draw_evidence(f, app, evidence);
    } else {
        // In a narrow window the evidence takes the chat's place while it
        // has the focus.
        let [queue, rest] = Layout::horizontal([
            Constraint::Length(QUEUE_WIDTH.min(body.width / 2)),
            Constraint::Min(10),
        ])
        .areas(body);
        draw_queue(f, app, queue);
        if app.focus == Focus::Evidence {
            draw_evidence(f, app, rest);
        } else {
            draw_chat(f, app, rest);
        }
    }
    if let Some(text) = notice {
        let style = if app.notice.is_some() { bold() } else { bad() };
        f.render_widget(
            Paragraph::new(Span::styled(format!(" {}", one_line(text)), style)),
            note,
        );
    }
    draw_footer(f, app, footer);
    match &app.mode {
        Mode::Confirm { plan, typed, .. } => draw_confirm(f, app, body, plan, typed),
        _ if app.help => draw_help(f, app, body),
        _ => {}
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let q = &app.queue;
    let running = app
        .rows()
        .iter()
        .filter(|(s, _)| *s == Section::Running)
        .count();
    let mut left = vec![
        Span::styled(" BELAY ", bold()),
        Span::raw(format!(" {}  ", app.repo_name)),
    ];
    left.push(match &q.supervisor {
        Some(s) if s.stale => Span::styled("! supervisor runs an older build", warn()),
        Some(_) => Span::styled("[ok] supervisor running", ok()),
        None if q.supervisor_needed => Span::styled("! supervisor needed", warn()),
        None if !app.loaded => Span::styled("reading the queue", dim()),
        None => Span::styled("no supervisor", dim()),
    });
    left.push(Span::styled(format!("  {running} running"), dim()));
    if !q.needs_you.is_empty() {
        left.push(Span::styled(
            format!("  ! {} need you", q.needs_you.len()),
            warn(),
        ));
    }
    if q.held {
        left.push(Span::styled("  starts held", warn()));
    }
    let session = match &app.session {
        Some(id) => format!(
            "claude · session {} ",
            id.chars().take(8).collect::<String>()
        ),
        None => "claude · no session yet ".into(),
    };
    let bar = Style::new().add_modifier(Modifier::REVERSED);
    f.render_widget(Paragraph::new(Line::from(left)).style(bar), area);
    f.render_widget(
        Paragraph::new(session).right_aligned().style(bar),
        Rect {
            x: area.x + area.width / 2,
            width: area.width - area.width / 2,
            ..area
        },
    );
}

/// The two lines of a queue row: what it is, and how it stands.
pub fn row_text(app: &App, row: &Row) -> (String, String) {
    let q = &app.queue;
    match row {
        Row::Need(i) => {
            let n = &q.needs_you[*i];
            let key = n.key.as_ref().map_or(String::new(), |k| format!(" {k}"));
            (
                format!("{}{key} {}", n.plan, need_label(n)),
                one_line(&n.text),
            )
        }
        Row::Task(pi, ti) => {
            let (p, t) = (&q.plans[*pi], &q.plans[*pi].tasks[*ti]);
            (format!("{} {}", p.id, t.key), task_line(t))
        }
        Row::Planning(i) => {
            let r = &q.planning[*i];
            (one_line(&r.goal_first_line), planning_state(r).into())
        }
        Row::Plan(i) => {
            let p = &q.plans[*i];
            let goal = p.goal_first_line.as_deref().map_or(String::new(), one_line);
            (format!("{} {}", p.id, plan_fact(p)), goal)
        }
    }
}

pub(super) fn need_label(n: &Need) -> &'static str {
    match n.kind {
        "needs_person" => "needs you",
        "publish" => "ready to publish",
        "blocked" => "blocked",
        "conflict" => "conflicts",
        "ready" => "ready to merge",
        "merge" => "to merge",
        "halted" => n.halted.unwrap_or("halted"),
        "cleanup" => "to clean up",
        "gate_fails" => "gate fails",
        "acceptance_gaps" => "acceptance gaps",
        "acceptance_unrun" => "acceptance not run",
        other => other,
    }
}

pub(super) fn plan_fact(p: &QueuedPlan) -> &'static str {
    match p.approval {
        _ if p.finished => "finished",
        _ if p.load_error.is_some() => "does not load",
        Approval::Approved => "approved",
        Approval::NotApproved => "waiting for approval",
        Approval::Changed => "changed since approval",
        Approval::Withdrawn => "withdrawn",
    }
}

/// How a running task stands: its attempt, and the blocking findings of
/// each review round as a number and a bar.
fn task_line(t: &QueuedTask) -> String {
    let mut out = t.state.clone();
    if let Some(a) = t.attempt {
        out.push_str(&format!(" · attempt {a}"));
    }
    if let Some(rounds) = t.blocking_per_round.as_ref().filter(|r| !r.is_empty()) {
        const BARS: [char; 5] = ['▁', '▂', '▃', '▅', '▇'];
        let bars: String = rounds.iter().map(|n| BARS[(*n as usize).min(4)]).collect();
        out.push_str(&format!(" · round {} {bars}", rounds.len()));
    }
    out
}

/// `s` followed by spaces up to `n` terminal cells (none when already that wide).
pub(super) fn pad_cells(s: &str, n: usize) -> String {
    let pad = n.saturating_sub(Span::raw(s).width());
    format!("{s}{}", " ".repeat(pad))
}

fn draw_queue(f: &mut Frame, app: &App, area: Rect) {
    let block = pane(app, "QUEUE", app.focus == Focus::Queue);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0;
    let mut section = None;
    let rows = app.rows();
    for (i, (s, row)) in rows.iter().enumerate() {
        if section != Some(*s) {
            if section.is_some() {
                lines.push(Line::default());
            }
            section = Some(*s);
            let count = rows.iter().filter(|(x, _)| x == s).count();
            let (mark, style) = match s {
                Section::NeedsYou => ("! ", warn().add_modifier(Modifier::BOLD)),
                _ => ("", bold()),
            };
            lines.push(Line::styled(
                format!("{mark}{} · {count}", s.title()),
                style,
            ));
        }
        let (head, sub) = row_text(app, row);
        if i == app.selected {
            selected_line = lines.len();
            // The whole line is reversed, so the selection reads without colour.
            lines.push(Line::styled(
                pad_cells(&format!("> {head}"), width),
                selected(),
            ));
        } else {
            lines.push(Line::raw(format!("  {head}")));
        }
        lines.push(Line::styled(format!("    {sub}"), dim()));
    }
    let finished: Vec<&str> = (app.queue.plans.iter())
        .filter(|p| p.finished)
        .map(|p| p.id.as_str())
        .collect();
    if !finished.is_empty() {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(Line::styled(
            format!("FINISHED · {}", finished.len()),
            dim().add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::styled(format!("  {}", finished.join(" ")), dim()));
    }
    if lines.is_empty() {
        let text = if app.loaded {
            "No plans."
        } else {
            "Reading the queue"
        };
        lines.push(Line::styled(text, dim()));
    }
    // Keep the selected row and its second line in view.
    let scroll = (selected_line + 2).saturating_sub(inner.height as usize) as u16;
    f.render_widget(Paragraph::new(lines).scroll((scroll, 0)), inner);
}

pub(super) fn chat_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();
    let mut last_was_you = false;
    for entry in &app.chat {
        match entry {
            ChatLine::You(text) => {
                if !lines.is_empty() {
                    lines.push(Line::default());
                }
                for (i, l) in wrap(text, width.saturating_sub(5)).into_iter().enumerate() {
                    let lead = if i == 0 {
                        Span::styled("YOU  ", bold())
                    } else {
                        Span::raw("     ")
                    };
                    lines.push(Line::from(vec![lead, Span::raw(l)]));
                }
            }
            ChatLine::Claude(text) => {
                if !last_was_you && !lines.is_empty() {
                    lines.push(Line::default());
                }
                for l in wrap(text, width.saturating_sub(2)) {
                    lines.push(Line::from(vec![Span::styled("│ ", dim()), Span::raw(l)]));
                }
            }
            ChatLine::Tool(text) => lines.push(Line::styled(format!("  ■ {text}"), dim())),
            ChatLine::Refused(text) => {
                for l in wrap(&format!("[refused] {text}"), width.saturating_sub(4)) {
                    lines.push(Line::styled(format!("    {l}"), bad()));
                }
            }
            ChatLine::Error(text) => {
                for l in wrap(&format!("[error] {text}"), width) {
                    lines.push(Line::styled(l, bad()));
                }
            }
        }
        last_was_you = matches!(entry, ChatLine::You(_));
    }
    if app.chat_busy {
        lines.push(Line::styled("  claude is working", dim()));
    }
    lines
}

fn draw_chat(f: &mut Frame, app: &App, area: Rect) {
    let block = pane(app, "CHAT · CLAUDE", app.focus == Focus::Chat);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [log, input] = Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(inner);
    app.chat_width.set(log.width as usize);
    let lines = chat_lines(app, log.width as usize);
    if lines.is_empty() {
        let hint = "Ask about the queue, a plan or the code. Claude reads; it cannot approve, \
                    publish or merge. Those are keys in this window.";
        let hint: Vec<Line> = wrap(hint, log.width as usize)
            .into_iter()
            .map(|l| Line::styled(l, dim()))
            .collect();
        f.render_widget(Paragraph::new(hint), log);
    } else {
        // Drawn from the end; `chat_scroll` is how many lines back.
        let over = lines.len().saturating_sub(log.height as usize);
        let top = over.saturating_sub(app.chat_scroll as usize) as u16;
        f.render_widget(Paragraph::new(lines).scroll((top, 0)), log);
    }
    let writing = app.mode == Mode::Write;
    let border = if writing { accent(app) } else { dim() };
    let text = if writing {
        // Show the end of a line that is longer than the box.
        let room = input.width.saturating_sub(5) as usize;
        let mut used = 0;
        let mut tail: Vec<char> = Vec::new();
        for c in app.input.chars().rev() {
            used += Span::raw(c.to_string()).width();
            if used > room {
                break;
            }
            tail.push(c);
        }
        let shown: String = tail.into_iter().rev().collect();
        Line::from(vec![
            Span::styled("> ", bold()),
            Span::raw(shown),
            Span::styled(" ", selected()),
        ])
    } else if app.chat_busy {
        Line::styled("> claude is working; esc interrupts", dim())
    } else {
        Line::styled("> press i to write to claude", dim())
    };
    f.render_widget(
        Paragraph::new(text).block(Block::bordered().border_style(border)),
        input,
    );
}

fn verdict(v: Verdict) -> (&'static str, Style) {
    match v {
        Verdict::Met => ("met    ", ok()),
        Verdict::Partly => ("partly ", warn()),
        Verdict::Missing => ("missing", bad()),
    }
}

fn heading(out: &mut Vec<Line<'static>>, text: &str, width: usize) {
    wrapped(out, &text.to_uppercase(), width, 0, bold());
}

fn wrapped(out: &mut Vec<Line<'static>>, text: &str, width: usize, indent: usize, style: Style) {
    for l in wrap(text, width.saturating_sub(indent)) {
        out.push(Line::styled(format!("{}{l}", " ".repeat(indent)), style));
    }
}

/// The lines of a plan, after a blank one. Returns the index in `out` of the
/// first line of each task, in the order of `p.tasks`. `rgb` is whether the
/// keys may be drawn in 24-bit colour.
pub(super) fn plan_lines(
    out: &mut Vec<Line<'static>>,
    rgb: bool,
    p: &QueuedPlan,
    width: usize,
) -> Vec<usize> {
    let mut task_lines = Vec::new();
    out.push(Line::default());
    heading(out, &format!("Plan {} · {}", p.id, plan_fact(p)), width);
    if let Some(goal) = &p.goal_first_line {
        wrapped(out, goal, width, 0, Style::new());
    }
    if let Some(e) = &p.load_error {
        wrapped(out, &format!("! {}", one_line(e)), width, 0, bad());
    }
    match &p.review {
        Some(PlanReview::Done {
            findings,
            blocking: 0,
        }) => out.push(Line::styled(
            format!("[ok] review: {findings} finding(s), none blocking"),
            ok(),
        )),
        Some(PlanReview::Done { findings, blocking }) => out.push(Line::styled(
            format!("[blocking] review: {blocking} blocking of {findings}"),
            bad(),
        )),
        Some(PlanReview::Running) => out.push(Line::styled("review running", dim())),
        Some(PlanReview::None) => out.push(Line::styled("! not reviewed", warn())),
        Some(PlanReview::DidNotRun(why)) => wrapped(
            out,
            &format!("! review did not run: {}", one_line(why)),
            width,
            0,
            warn(),
        ),
        None => {}
    }
    if let Some((n, limit)) = p.reviews {
        out.push(Line::styled(format!("review {n} of {limit}"), dim()));
    }
    if !p.tasks.is_empty() {
        out.push(Line::default());
        heading(out, &format!("Tasks · {}", p.tasks.len()), width);
        for t in &p.tasks {
            task_lines.push(out.len());
            let style = match t.state.as_str() {
                "merged" => ok(),
                "stalled" | "needs_person" | "cancelled" => bad(),
                _ => Style::new(),
            };
            out.push(Line::from(vec![
                Span::raw(format!("{}  ", t.key)),
                Span::styled(t.state.clone(), style),
            ]));
            if let Some(w) = &t.waits_on {
                wrapped(out, &one_line(w), width, 4, dim());
            }
        }
    }
    if let Some(a) = &p.acceptance {
        out.push(Line::default());
        heading(out, "Acceptance", width);
        if a.stale {
            wrapped(
                out,
                "! This result is of an earlier revision of the plan or goal.",
                width,
                0,
                warn(),
            );
        }
        match &a.status {
            Status::Running => out.push(Line::styled("running", dim())),
            Status::DidNotRun(why) => wrapped(
                out,
                &format!("! did not run: {}", one_line(why)),
                width,
                0,
                warn(),
            ),
            Status::None => {}
            Status::Done(r) => {
                out.push(match &r.gate {
                    GateResult::Passed { .. } => Line::styled("[ok] gate passed", ok()),
                    GateResult::Failed { .. } => Line::styled("[failed] gate failed", bad()),
                    GateResult::DidNotRun { reason } => {
                        Line::styled(format!("! gate did not run: {}", one_line(reason)), warn())
                    }
                });
                match &r.review {
                    ReviewResult::DidNotRun { reason } => wrapped(
                        out,
                        &format!("! review did not run: {}", one_line(reason)),
                        width,
                        0,
                        warn(),
                    ),
                    ReviewResult::Done { parts, .. } => {
                        for part in parts {
                            let (word, style) = verdict(part.verdict);
                            let id = part.id.as_ref().map_or(String::new(), |i| format!("{i} "));
                            let title = format!("{id}{}", one_line(&part.part));
                            let room = width.saturating_sub(8);
                            for (i, l) in wrap(&title, room).into_iter().enumerate() {
                                let lead = if i == 0 {
                                    Span::styled(format!("{word} "), style)
                                } else {
                                    Span::raw(" ".repeat(8))
                                };
                                out.push(Line::from(vec![lead, Span::raw(l)]));
                            }
                            wrapped(out, &one_line(&part.evidence), width, 8, dim());
                        }
                    }
                }
            }
        }
    }
    if p.actions.contains(&"approve") {
        out.push(Line::default());
        out.push(Line::from(vec![
            person_key(rgb, "A"),
            Span::raw(" approve this plan  "),
            Span::styled("[enter]", bold()),
            Span::raw(" what it approves"),
        ]));
    }
    task_lines
}

/// The lines of a queue entry that needs the person: what it is, its text,
/// the actions that apply now and the pull request.
pub(super) fn need_lines(out: &mut Vec<Line<'static>>, n: &Need, width: usize, belay: bool) {
    heading(out, &format!("{} · {}", n.plan, need_label(n)), width);
    wrapped(out, &n.text, width, 0, Style::new());
    let other: Vec<&str> = n
        .actions
        .iter()
        .copied()
        .filter(|a| *a != "approve")
        .collect();
    if !other.is_empty() {
        out.push(Line::default());
        wrapped(
            out,
            &if belay {
                format!("Applies now: {} (press a)", other.join(", "))
            } else {
                format!("Applies now, from the command line: {}", other.join(", "))
            },
            width,
            0,
            dim(),
        );
    }
    if let Some(url) = &n.pr_url {
        wrapped(out, url, width, 0, dim());
    }
}

/// The lines of a planner run: how it stands, its goal, its questions or why
/// it failed.
pub(super) fn planning_lines(out: &mut Vec<Line<'static>>, r: &plan_run::Listed, width: usize) {
    heading(out, planning_state(r), width);
    wrapped(out, &r.goal, width, 0, Style::new());
    match &r.state {
        plan_run::State::Ended(plan_run::Ended::Questions(questions)) => {
            out.push(Line::default());
            heading(out, "Questions", width);
            for question in questions {
                wrapped(out, &format!("? {}", one_line(question)), width, 0, warn());
            }
        }
        plan_run::State::Ended(plan_run::Ended::Failed { reason }) => wrapped(
            out,
            &format!("[failed] {}", one_line(reason)),
            width,
            0,
            bad(),
        ),
        _ => {}
    }
}

/// What is known about the selected entry, from the queue alone.
pub fn evidence_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let q = &app.queue;
    let mut out = Vec::new();
    let Some(row) = app.selected_row() else {
        out.push(Line::styled("Nothing is selected.", dim()));
        return out;
    };
    match &row {
        Row::Need(i) => {
            need_lines(&mut out, &q.needs_you[*i], width, false);
        }
        Row::Task(pi, ti) => {
            let t = &q.plans[*pi].tasks[*ti];
            heading(&mut out, &format!("{} · {}", t.key, t.state), width);
            if let Some(title) = &t.title {
                wrapped(&mut out, title, width, 0, Style::new());
            }
            out.push(Line::styled(task_line(t), dim()));
            let allowed = t
                .starts_allowed
                .map_or(String::new(), |n| format!(" of {n}"));
            out.push(Line::styled(
                format!("starts used: {}{allowed}", t.starts_used),
                dim(),
            ));
            if let Some(reason) = &t.reason {
                wrapped(&mut out, &one_line(reason), width, 0, warn());
            }
            if let Some(url) = &t.pr_url {
                wrapped(&mut out, url, width, 0, dim());
            }
        }
        Row::Planning(i) => {
            planning_lines(&mut out, &q.planning[*i], width);
        }
        Row::Plan(_) => {}
    }
    if let Some(p) = app.selected_plan() {
        plan_lines(&mut out, app.true_color, p, width);
    }
    if app.peek_dir().is_some() && app.approvable().is_none() {
        out.push(Line::default());
        out.push(Line::from(view_key("enter", "transcript")));
    }
    // A plan row starts with the blank line that separates sections.
    if out.first().is_some_and(|l| l.width() == 0) {
        out.remove(0);
    }
    out
}

fn draw_evidence(f: &mut Frame, app: &App, area: Rect) {
    let title = match &app.detail {
        Some((what, _)) => format!("EVIDENCE · {}", what.to_uppercase()),
        None => "EVIDENCE".into(),
    };
    let block = pane(app, &title, app.focus == Focus::Evidence);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let width = inner.width as usize;
    let lines = match &app.detail {
        Some((_, text)) => wrap(text, width).into_iter().map(Line::raw).collect(),
        None => evidence_lines(app, width),
    };
    let last = lines.len().saturating_sub(inner.height as usize) as u16;
    f.render_widget(
        Paragraph::new(lines).scroll((app.evidence_scroll.min(last), 0)),
        inner,
    );
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let mode = match app.mode {
        Mode::Normal => " NORMAL ",
        Mode::Write => " WRITE ",
        Mode::Find => " FIND ",
        Mode::Confirm { .. } => " CONFIRM ",
    };
    let mut spans = vec![
        Span::styled(mode, selected().add_modifier(Modifier::BOLD)),
        Span::raw(" "),
    ];
    match app.mode {
        Mode::Normal => {
            spans.extend(view_key("j/k", "move"));
            spans.extend(view_key("J/K", "scroll"));
            spans.extend(view_key("tab", "pane"));
            spans.extend(view_key("enter", "detail"));
            spans.extend(view_key("i", "write"));
            if app.approvable().is_some() {
                spans.push(person_key(app.true_color, "A"));
                spans.push(Span::raw(" approve  "));
            }
            if app.chat_busy {
                spans.extend(view_key("esc", "interrupt"));
            }
            spans.extend(view_key("r", "refresh"));
        }
        Mode::Write => {
            spans.extend(view_key("enter", "send"));
            spans.extend(view_key("esc", "back to normal"));
        }
        // Only Belay enters it; the classic layout never shows it.
        Mode::Find => {
            spans.extend(view_key("enter", "keep"));
            spans.extend(view_key("esc", "clear"));
        }
        Mode::Confirm { .. } => {
            spans.push(person_key(app.true_color, "enter"));
            spans.push(Span::raw(" approve  "));
            spans.extend(view_key("esc", "back"));
            spans.push(Span::styled("other keys are off while you confirm", dim()));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    if app.mode == Mode::Normal {
        // In a narrow window these take the place of the last keys on the left.
        let mut keys = vec![Span::raw("  ")];
        keys.extend([view_key("?", "help"), view_key("q", "quit")].concat());
        let right = Line::from(keys);
        let w = (right.width() as u16).min(area.width);
        let at = Rect {
            x: area.x + area.width - w,
            width: w,
            ..area
        };
        f.render_widget(Clear, at);
        f.render_widget(Paragraph::new(right), at);
    }
}

/// A box of `height` lines in the middle of `area`.
fn popup(area: Rect, width: u16, height: u16) -> Rect {
    let (w, h) = (width.min(area.width), height.min(area.height));
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

fn draw_confirm(f: &mut Frame, app: &App, body: Rect, plan: &str, typed: &str) {
    let area = popup(body, 62, 8);
    f.render_widget(Clear, area);
    let block = pane(app, &format!("APPROVE PLAN {plan}"), true);
    let lines = vec![
        Line::raw("Only a person approves a plan. It is approved as it is"),
        Line::raw("stored now, and its tasks may start."),
        Line::default(),
        Line::from(vec![
            Span::raw(format!("Type the plan id ({plan}) to approve:  ")),
            Span::styled(typed.to_owned(), bold()),
            Span::styled(" ", selected()),
        ]),
        Line::default(),
        Line::from(vec![
            person_key(app.true_color, "enter"),
            Span::raw(format!(" approve {plan}  ")),
            Span::styled("[esc]", bold()),
            Span::raw(" back, nothing changes"),
        ]),
    ];
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_help(f: &mut Frame, app: &App, body: Rect) {
    let keys: [(&str, &str); 11] = [
        ("j / k", "move in the queue, from any pane"),
        (
            "J / K",
            "scroll the chat when it has the focus, else the evidence",
        ),
        ("g / G", "first and last entry of the queue"),
        ("tab", "next pane"),
        ("enter", "transcript, or what approving the plan approves"),
        ("i", "write to claude; esc comes back to normal"),
        ("esc", "interrupt claude while it works"),
        ("r", "read the queue now"),
        ("A", "approve the selected plan, by typing its id"),
        ("?", "this help"),
        ("q", "quit"),
    ];
    let area = popup(body, 66, keys.len() as u16 + 4);
    f.render_widget(Clear, area);
    let mut lines: Vec<Line> = keys
        .iter()
        .map(|(k, what)| {
            Line::from(vec![
                Span::styled(pad_cells(k, 7), bold()),
                Span::raw(*what),
            ])
        })
        .collect();
    lines.push(Line::default());
    lines.push(Line::styled(
        "A key drawn as a filled block changes state.",
        dim(),
    ));
    f.render_widget(Paragraph::new(lines).block(pane(app, "KEYS", true)), area);
}
