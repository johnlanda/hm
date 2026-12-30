use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::belay::mark_span;
use super::dispatch;
use super::graph::{Kin, Layout, RowTask, Trace};

pub fn lane_cells(lanes: usize, width: usize) -> usize {
    (2 * lanes).min((width / 4).max(4)).min(width)
}

#[derive(Clone, Default)]
struct Cell {
    mark: Option<Span<'static>>,
    corner: Option<char>,
    vs: bool,
    vd: bool,
    hs: bool,
    hd: bool,
}

impl Cell {
    fn span(&self) -> Span<'static> {
        if let Some(m) = &self.mark {
            return m.clone();
        }
        let vert = self.vs || self.vd;
        let ch = match self.corner {
            Some('╰') if vert => '├',
            Some('╯') if vert => '┤',
            Some(c) => c,
            None if vert => [['┆', '│'], ['│', '│']][usize::from(self.vs)][usize::from(self.hs)],
            None if self.hs => '─',
            None if self.hd => '┄',
            None => ' ',
        };
        Span::raw(ch.to_string())
    }
}

fn cut(s: &str, n: usize) -> String {
    if Span::raw(s).width() <= n {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        if Span::raw(format!("{out}{c}")).width() > n.saturating_sub(1) {
            break;
        }
        out.push(c);
    }
    if n > 0 {
        out.push('…');
    }
    out
}

/// Wrap at spaces to `width` cells; a word wider than `width` is split by cells.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let (mut lines, mut cur) = (Vec::new(), String::new());
    for word in text.split(' ') {
        let mut w = word.to_string();
        while w.chars().count() > 1 && Span::raw(w.as_str()).width() > width {
            let mut pre = String::new();
            for c in w.chars() {
                if !pre.is_empty() && Span::raw(format!("{pre}{c}")).width() > width {
                    break;
                }
                pre.push(c);
            }
            lines.extend((!cur.is_empty()).then(|| std::mem::take(&mut cur)));
            w = w.split_off(pre.len());
            lines.push(pre);
        }
        if !cur.is_empty() && Span::raw(format!("{cur} {w}")).width() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&w);
    }
    lines.push(cur);
    lines
}

fn reason(t: &RowTask) -> String {
    let mut parts = Vec::new();
    if let Some((_, n)) = t.pr_url.as_deref().and_then(|u| u.rsplit_once("/pull/"))
        && !n.is_empty()
        && n.chars().all(|c| c.is_ascii_digit())
    {
        parts.push(format!("#{n}"));
    }
    if !t.blocking_per_round.is_empty() {
        let r: Vec<String> = t.blocking_per_round.iter().map(u32::to_string).collect();
        parts.push(format!("rounds {}", r.join("→")));
    }
    if t.waits_on.is_some() && t.waits_on != t.pr_url {
        parts.extend(t.waits_on.clone());
    }
    parts.join(" · ")
}

/// Lanes drawn before the count column, or `None` when nothing folds.
fn folded_from(layout: &Layout, lane_cells: usize) -> Option<usize> {
    (2 * layout.lanes > lane_cells).then(|| lane_cells.saturating_sub(4) / 2)
}

/// `tasks[i]` is the task of layout row i; the row drawn is `tasks[row]`.
pub fn row_line(
    layout: &Layout,
    row: usize,
    tasks: &[RowTask],
    trace: Option<&Trace>,
    lane_cells: usize,
    width: usize,
) -> Line<'static> {
    let fold = folded_from(layout, lane_cells);
    let cc = lane_cells.saturating_sub(4);
    let folded = |lane: usize| fold.is_some_and(|k| lane >= k);
    let col = |lane: usize| if folded(lane) { cc } else { 2 * lane };
    let mut cells = vec![Cell::default(); lane_cells];
    for (rt, r) in layout.rows.iter().enumerate() {
        let dashed = tasks[rt].state == "planned";
        for &rn in &r.needs {
            let (a, b) = (layout.rows[rn].lane, r.lane);
            if (a == b && rt == rn + 1) || (folded(a) && folded(b)) {
                continue;
            }
            if row > rn
                && row < rt
                && !folded(a)
                && let Some(c) = cells.get_mut(col(a))
            {
                c.vs |= !dashed;
                c.vd |= dashed;
            }
            if row == rt && a != b {
                let (ca, cb) = (col(a), col(b));
                for i in ca.min(cb) + 1..ca.max(cb) {
                    if let Some(c) = cells.get_mut(i) {
                        c.hs |= !dashed;
                        c.hd |= dashed;
                    }
                }
                if let Some(c) = cells.get_mut(ca) {
                    c.corner.get_or_insert(if a < b { '╰' } else { '╯' });
                }
            }
        }
    }
    let m = dispatch::mark(&tasks[row].state);
    if let Some(c) = cells.get_mut(col(layout.rows[row].lane)) {
        c.mark = Some(mark_span(m));
    }
    let mut spans: Vec<Span<'static>> = cells.iter().map(Cell::span).collect();
    if let Some(k) = fold {
        let n = layout.lanes - k;
        let count = if n > 99 {
            "+…".into()
        } else {
            format!("+{n}")
        };
        for (i, ch) in count.chars().enumerate() {
            if let Some(s) = spans.get_mut(cc + 1 + i) {
                *s = Span::raw(ch.to_string());
            }
        }
    }
    let t = &tasks[row];
    let key = cut(&t.key, 24);
    spans.push(Span::raw(format!(" {key}  ")));
    spans.push(mark_span(m));
    spans.push(Span::raw(format!(" {}", t.state)));
    let used: usize = spans.iter().map(Span::width).sum();
    let why = match trace {
        Some(tr) => match tr.kin[row] {
            Kin::Selected => "selected",
            Kin::Upstream => "upstream",
            Kin::Downstream => "downstream",
            Kin::Other => "other branch",
        }
        .to_string(),
        None => reason(t),
    };
    let room = width.saturating_sub(used + 2);
    if room >= 4 && !why.is_empty() {
        spans.push(Span::raw(format!("  {}", cut(&why, room))));
    }
    let dim = trace.is_some_and(|tr| tr.kin[row] == Kin::Other);
    let mut left = width;
    let mut out = Vec::new();
    for s in spans {
        let content = cut(&s.content, left);
        left = left.saturating_sub(s.width());
        if !content.is_empty() {
            let dimmed = s.style.add_modifier(Modifier::DIM);
            out.push(Span::styled(content, if dim { dimmed } else { s.style }));
        }
    }
    Line::from(out)
}

pub fn footer_lines(
    layout: &Layout,
    trace: Option<&Trace>,
    selected: Option<usize>,
    lane_cells: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let any = layout.rows.iter().enumerate().any(|(r, row)| {
        row.needs
            .iter()
            .any(|&n| !(layout.rows[n].lane == row.lane && r == n + 1))
    });
    if any {
        out.push(Line::styled(
            "│ needs · ┆ needs, not started",
            Style::new().fg(Color::DarkGray),
        ));
    }
    if let Some(t) = trace {
        out.push(Line::from(format!(
            "upstream {} · downstream {}",
            t.upstream, t.downstream
        )));
    }
    if let (Some(_), Some(s)) = (folded_from(layout, lane_cells), selected) {
        let keys: Vec<&str> = layout.rows[s]
            .needs
            .iter()
            .map(|&n| layout.rows[n].key.as_str())
            .collect();
        if !keys.is_empty() {
            let text = format!("needs: {}", keys.join(", "));
            out.extend(wrap(&text, width).into_iter().map(Line::from));
        }
    }
    out
}
