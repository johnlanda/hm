// hm: the plans of the repository the focused terminal is in, as `hm queue`
// shows them, with the steps only a person may take.
//
// The panel holds no logic of its own: it draws `hm queue --json` and runs
// `hm` commands. Approve, Publish, Clean up, Cancel, Stop, Continue, Hold and
// Release and Reword are click handlers behind a dialog and nothing else. They must never become mod commands,
// palette entries or keys: those can be run from a shell with `herdr-app do`,
// and these steps are for a person.
//
// A read-only Backlog dialog lists the entries `hm backlog list --json` prints;
// a click on an entry shows it in full in place of the list;
// no button there changes an entry.
//
// The same file draws the dialogs: opened with props { dialog, ... }.

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { exec, home, checking, focused, panes, theme, run, props, notify, openOverlay, closeOverlay, shared, setShared } from "herdr";

const POLL_MS = 2000;
const REFRESH_EVERY = 3; // polls between refreshes when nothing else changed
const DONE_KEY = "hm.command-done"; // the dialog publishes here after a command succeeds
const STARTED_KEY = "hm.supervisor-started"; // startSupervisor publishes here the time until which every poll reads the queue
const STARTED_WINDOW_MS = 10000;
const NEWER_HM = "this panel needs a newer hm";

// `hm` as the person's shell finds it, else where the build installs it.
let program = "hm";
async function hm(args, cwd) {
  try {
    return await exec(program, args, { cwd, timeout: 120000 });
  } catch (e) {
    if (program !== "hm") throw e;
    program = `${home()}/.hm-runs/bin/hm`;
    return await exec(program, args, { cwd, timeout: 120000 });
  }
}

// The folder of the focused terminal; with the panel itself focused, of
// any terminal in the tab. Null when there is none.
function focusedFolder() {
  const f = focused();
  return f?.cwd ?? panes().find((p) => p.tab === f?.tab && p.cwd)?.cwd ?? null;
}

// The terminal pane of this tab that is in `folder`, to split for a viewer.
function terminalPane(folder) {
  const tab = focused()?.tab;
  const here = panes().filter((p) => p.tab === tab && p.terminal);
  return (here.find((p) => p.cwd === folder) ?? here[0])?.pane;
}

// Splits a pane below `pane` and names it, so panes that scroll stay tellable apart.
// run() returns nothing and panes() does not list the new pane until later, so the
// name is given on a following poll, to the unnamed pane that was not there before.
// The waiting names are kept in Herdr's shared store, not in this module: the
// panel's script does not keep its variables across the change of panes.
// shortcut: two panes opened within one poll can swap names; needs pane.split to
// return the pane's id to fix.
const UNNAMED_KEY = "hm.unnamed-panes"; // JSON: [{ before: [pane ids], name, until: ms }]
const NAME_WINDOW_MS = 15000;

function unnamedPanes() {
  try {
    const v = JSON.parse(shared(UNNAMED_KEY) || "[]");
    return Array.isArray(v) ? v : [];
  } catch (_e) {
    return [];
  }
}

function openPane(name, pane, argv) {
  const waiting = unnamedPanes();
  waiting.push({ before: panes().map((p) => p.pane), name, until: Date.now() + NAME_WINDOW_MS });
  setShared(UNNAMED_KEY, JSON.stringify(waiting));
  run("pane.split", { direction: "down", pane, argv });
}

function nameOpenedPanes() {
  const waiting = unnamedPanes();
  if (waiting.length === 0) return;
  const all = panes();
  const left = waiting.filter((u) => {
    const made = all.find((p) => !u.before.includes(p.pane) && p.terminal && !p.name);
    if (made) {
      run("pane.rename", { pane: made.pane, name: u.name });
      made.name = u.name; // so a second waiting name does not take the same pane
    }
    return !made && Date.now() < u.until;
  });
  setShared(UNNAMED_KEY, JSON.stringify(left));
}

// `hm peek --follow` exits when its thread or run has ended, and a pane closes
// with its program. This keeps the pane, and what peek printed, until Enter.
function peekArgv(dir) {
  return ["sh", "-c", '"$0" peek --run-dir "$1" --follow; printf "\\n[ended: press Enter to close this pane] "; read _', program, dir];
}

// Splits a pane running the supervisor for the whole repository.
function startSupervisor(folder, pane) {
  setShared(STARTED_KEY, String(Date.now() + STARTED_WINDOW_MS));
  openPane("hm work", pane, [program, "work", "--repo", folder, "--watch"]);
}

const ACTION_LABEL = { cancel: "Cancel…", stop: "Stop…", continue: "Continue…", hold: "Hold…", release: "Release…", amend: "Reword…" };

// The proposal line under a task, as `hm queue` words it; empty when there is
// none or its state is not known. Whitespace is collapsed as the queue does.
function proposalText(pr) {
  if (!pr || typeof pr !== "object") return "";
  const one = (s) => String(s ?? "").split(/\s+/).join(" ").trim();
  if (pr.state === "none" || pr.state === "running") return `proposal: ${pr.state}`;
  if (pr.state === "ready") return `proposal: ready  ${one(pr.title)}`;
  if (pr.state === "declined" || pr.state === "did not run") return `proposal: ${pr.state}  ${one(pr.reason)}`;
  return "";
}

function destLines(d) {
  return `${d.repo} (remote ${d.remote}, ${d.push_url}), branch ${d.branch}`;
}

// The goal, backlog and plan review lines the Approve dialog shows above the
// tasks. Empty when the preview has none of them.
function approveContext(d) {
  const lines = [];
  if (typeof d.goal === "string") {
    lines.push("Goal:", ...d.goal.split("\n").map((l) => `  ${l}`));
  }
  if (Array.isArray(d.backlog) && d.backlog.length) {
    lines.push("Backlog:");
    for (const b of d.backlog) {
      const closed = b.open === false ? "  (closed)" : "";
      const noTask = !Array.isArray(b.tasks) || b.tasks.length === 0 ? "  (no task)" : "";
      lines.push(`  #${b.id}  ${b.title ?? "(title unknown)"}${closed}${noTask}`);
    }
  }
  const r = d.review;
  if (r && typeof r === "object") {
    if (r.state === "done") {
      const all = Array.isArray(r.findings) ? r.findings : [];
      lines.push(`Review: ${all.length} ${all.length === 1 ? "finding" : "findings"}`);
      const sorted = [...all.filter((f) => f.severity === "blocking"), ...all.filter((f) => f.severity !== "blocking")];
      for (const f of sorted) {
        const [first, ...rest] = String(f.text ?? "").split("\n");
        lines.push(`  ${f.severity}  ${f.task ?? "plan"}  ${first}`);
        for (const l of rest) lines.push(`    ${l}`);
      }
    } else if (r.state === "none") {
      lines.push("Review: the plan has not been reviewed.");
    } else if (r.state === "running") {
      lines.push("Review: running; findings are not ready yet.");
    } else if (r.state === "did not run") {
      lines.push(`Review: did not run: ${r.reason}`);
    }
  }
  return lines;
}

// The review of a plan as the text form of `hm queue` words it; empty when
// there is none or its state is not known.
function reviewText(r) {
  if (r?.state === "running") return "review running";
  if (r?.state === "none") return "not reviewed";
  if (r?.state === "did not run") return "review did not run";
  if (r?.state !== "done") return "";
  const n = r.findings;
  if (r.blocking > 0) return `review: ${r.blocking} blocking of ${n}`;
  if (n === 0) return "review: no findings";
  return n === 1 ? "review: 1 finding, none blocking" : `review: ${n} findings, none blocking`;
}

// How many reviews a plan waiting for approval has had, and the limit; empty
// when the queue gives none.
function reviewCount(plan) {
  return plan.reviews != null && typeof plan.reviews === "object"
    ? `review ${plan.reviews.count} of ${plan.reviews.limit}`
    : "";
}

// The acceptance of a finished plan as the text form of `hm queue` words it;
// empty when there is none.
function acceptanceText(a) {
  if (a == null) return "";
  const word = a.stale === true ? "acceptance (of an earlier revision)" : "acceptance";
  if (a.state === "running") return `${word} running`;
  if (a.state === "did not run") return `${word} did not run`;
  if (a.state !== "done") return "";
  const gate = { passed: "gate passed", failed: "gate failed", "did not run": "gate did not run" }[a.gate?.state] ?? "";
  const n = Array.isArray(a.observations) ? a.observations.length : 0;
  const omissions = n === 1 ? "; 1 possible omission" : n > 1 ? `; ${n} possible omissions` : "";
  return `${word}: ${a.met} met, ${a.partly} partly, ${a.missing} missing${gate ? `; ${gate}` : ""}${omissions}`;
}

// The lines of the acceptance dialog, from the acceptance object as given.
function acceptanceLines(a) {
  if (a?.state === "running") return ["The acceptance is running."];
  if (a?.state !== "done") {
    const lines = [`The acceptance did not run: ${a?.reason ?? ""}`];
    if (a?.gate) lines.push("", ...gateLines(a.gate));
    return lines;
  }
  const lines = [a.summary ?? "", ""];
  for (const p of a.parts ?? []) lines.push(`${p.verdict}: ${p.part}`, `    ${p.evidence}`);
  if (Array.isArray(a.observations) && a.observations.length > 0) lines.push("", "Possible omissions", ...a.observations.map(String));
  return lines.concat("", gateLines(a.gate));
}

function gateLines(g) {
  if (g?.state === "passed") return [`Gate: passed in ${g.duration_ms} ms`];
  if (g?.state === "failed") return [`Gate: failed in ${g.duration_ms} ms`, ...String(g.tail ?? "").split("\n")];
  if (g?.state === "did not run") return [`Gate: did not run: ${g.reason}`];
  return [];
}

// Whether approving goes past a review that blocks or is missing.
function needsAnyway(r) {
  return r?.state === "none" || r?.state === "did not run" || (r?.state === "done" && r.blocking > 0);
}

// The first line of the approve dialog, from the preview's own review.
function approveReason(r) {
  if (r?.state === "none") return "The plan has not been reviewed.";
  if (r?.state === "did not run") return `The plan review did not run: ${r.reason}`;
  if (r?.state !== "done") return null;
  const n = r.blocking ?? (Array.isArray(r.findings) ? r.findings.filter((f) => f.severity === "blocking").length : 0);
  return n > 0 ? `The plan review found ${n} blocking ${n === 1 ? "finding" : "findings"}; approving does not resolve them.` : null;
}

function stateColor(t, state) {
  return { running: t.working, approved: t.accent, pr_open: t.accent, merged: t.done, needs_person: t.blocked }[state] ?? t.dim;
}

function stateLabel(state) {
  return { pr_open: "pull request open", needs_person: "needs you" }[state] ?? state;
}

// Time since a start given in seconds since the epoch: 5s, 4m, 1h 5m.
function elapsedText(startedAt) {
  const s = Math.max(0, Math.floor(Date.now() / 1000 - Number(startedAt)));
  if (!Number.isFinite(s)) return "";
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

export default class Hm extends View {
  init(_props, cx) {
    this.dialog = props()?.dialog ?? null;
    if (this.dialog) return this.initDialog(cx);
    this.cwd = null; // the last focused folder looked at
    this.folder = null; // the repository shown: the top of its working tree
    this.data = null; // parsed `hm queue --json`
    this.error = null;
    this.prev = null; // { needs, finished } of the last snapshot of this repository
    this.ticks = 0;
    this.seenDone = shared(DONE_KEY); // the last value of DONE_KEY acted on
    this.busy = false;
    this.showFinished = false;
    this.backlogOpen = null; // the number of open backlog entries, or null
    if (checking()) return;
    cx.timer.every(POLL_MS, (cx) => this.poll(cx));
    this.poll(cx);
  }

  // Runs with the window hidden too: that is when a toast is most use.
  // The panel follows focus only into a repository. Focus on a terminal
  // elsewhere (a log viewer, a shell at home) leaves the shown one in place.
  poll(cx) {
    this.ticks += 1;
    nameOpenedPanes();
    const cwd = focusedFolder();
    if (cwd && cwd !== this.cwd) {
      this.cwd = cwd;
      cx.spawn(async (cx) => {
        let top = null;
        try {
          const r = await exec("git", ["-C", cwd, "rev-parse", "--show-toplevel"], { timeout: 10000 });
          if (r.code === 0) top = r.stdout.trim();
        } catch (_e) {}
        if (!top || top === this.folder || cwd !== this.cwd) return;
        this.folder = top;
        this.data = null;
        this.error = null;
        this.prev = null;
        this.refresh(cx);
      });
    } else {
      const done = shared(DONE_KEY);
      // A signal stays pending while a read is running: that read may have
      // started before the command, so a new one follows when it ends.
      const told = done !== this.seenDone && !this.busy;
      if (told) this.seenDone = done;
      // Until the time startSupervisor recorded, every poll reads the queue.
      const soon = Date.now() < Number(shared(STARTED_KEY));
      if (told || soon || this.ticks % REFRESH_EVERY === 0) this.refresh(cx);
    }
  }

  refresh(cx) {
    if (this.busy || !this.folder) return cx.notify();
    this.busy = true;
    const folder = this.folder;
    cx.spawn(async (cx) => {
      try {
        const r = await hm(["queue", "--json", "--repo", folder], folder);
        // Another repository was focused meanwhile: drop this answer, but
        // fall through so `busy` is cleared and the next poll reads again.
        if (folder !== this.folder) {
        } else if (r.code === 0) {
          const data = JSON.parse(r.stdout);
          if (data?.version !== 2) {
            this.data = null;
            this.error = NEWER_HM;
          } else {
            this.announce(data);
            this.data = data;
            this.error = null;
          }
        } else {
          this.data = null;
          this.error = r.stderr.trim() || "hm queue failed";
        }
      } catch (e) {
        this.data = null;
        this.error = String(e?.message ?? e);
      }
      try {
        const b = await hm(["backlog", "list", "--json", "--repo", folder], folder);
        if (folder === this.folder) {
          const d = b.code === 0 ? JSON.parse(b.stdout) : null;
          this.backlogOpen = d?.version === 1 && Array.isArray(d.entries) ? d.entries.length : null;
        }
      } catch (_e) {
        if (folder === this.folder) this.backlogOpen = null;
      } finally {
        this.busy = false;
        cx.notify();
      }
    });
  }

  // A toast for each entry that starts to need the person and each plan that
  // becomes finished. Nothing for the first snapshot of a repository.
  announce(data) {
    const needs = data.needs_you ?? [];
    const finished = data.plans.filter((p) => p.finished && p.approval !== "withdrawn").map((p) => p.id);
    const prev = this.prev;
    this.prev = { needs: new Set(needs.map((n) => n.id)), finished: new Set(finished) };
    if (!prev) return;
    for (const n of needs) {
      if (prev.needs.has(n.id)) continue;
      if (n.kind === "ready") notify({ title: "hm: ready to merge", body: n.text, level: "success" });
      else notify({ title: "hm: needs you", body: n.text, level: "warning" });
    }
    for (const id of finished) if (!prev.finished.has(id)) notify({ title: `hm: ${id} is finished`, body: "", level: "success" });
  }

  dialogFor(kind, extra, size) {
    openOverlay({ mod: "hm", kind: "dialog", modal: true, width: size[0], height: size[1], props: { dialog: kind, folder: this.folder, pane: terminalPane(this.folder), ...extra } });
  }

  // A dialog for cancel, stop or continue. Everything it will run with is
  // taken from the snapshot now shown.
  taskDialog(kind, plan, k) {
    this.dialogFor(kind, { plan: plan.id, key: k.key, title: k.title ?? null, state: k.state, attempt: k.attempt ?? 0, approval: plan.approval_id == null ? "none" : String(plan.approval_id), proposal: k.proposal?.state ?? null }, [520, 320]);
  }

  button(t, id, label, onClick, strong) {
    return div().id(id).px(7).h(21).flex().items_center().rounded(5).text_size(12).cursor_pointer()
      .border_1().border_color(strong ? t.solid : t.input).bg(strong ? t.solid : t.raised)
      .text_color(strong ? t.solid_foreground : t.foreground)
      .hover((s) => s.opacity(0.85))
      .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
      .on_click(onClick).child(label);
  }

  // The button() shape in dim colours, with no pointer, hover or click.
  disabledButton(t, id, label) {
    return div().id(id).px(7).h(21).flex().items_center().rounded(5).text_size(12)
      .border_1().border_color(t.input).bg(t.raised).text_color(t.dim).child(label);
  }

  taskRow(t, plan, k) {
    const id = `${plan.id}-${k.key}`;
    const buttons = [];
    if (k.state === "running" && k.run_dir)
      buttons.push(this.button(t, `log-${id}`, "Log", () => openPane(`log: ${plan.id} ${k.key}`, terminalPane(this.folder), ["tail", "-n", "200", "-f", `${k.run_dir}/supervisor.log`])));
    if (k.run_dir)
      buttons.push(this.button(t, `peek-${id}`, "Peek", () => openPane(`peek: ${plan.id} ${k.key}`, terminalPane(this.folder), peekArgv(k.run_dir))));
    if (k.pr_url) buttons.push(this.button(t, `open-${id}`, "View pull request", () => exec("open", [k.pr_url]), k.state === "pr_open"));
    for (const a of ["cancel", "stop", "continue"])
      if ((k.actions ?? []).includes(a)) buttons.push(this.button(t, `${a}-${id}`, ACTION_LABEL[a], () => this.taskDialog(a, plan, k)));
    if ((k.actions ?? []).includes("amend"))
      buttons.push(this.button(t, `amend-${id}`, ACTION_LABEL.amend, () => this.dialogFor("amend", { plan: plan.id, key: k.key }, [680, 560])));
    const proposal = proposalText(k.proposal);
    const rounds = k.blocking_per_round?.length ? `blocking per round: ${k.blocking_per_round.join(" → ")}` : null;
    const detail = [k.reason, k.waits_on, rounds].filter(Boolean).join(" · ");
    const conflicts = typeof k.conflicts_with === "string" && k.conflicts_with !== "";
    const dot = conflicts ? t.blocked : stateColor(t, k.state);
    return v_flex().id(`task-${id}`).px(10).py(6).gap(3).hover((s) => s.bg(t.hover))
      .child(h_flex().items_center().gap(7)
        .child(div().w(7).h(7).rounded(4).flex_none().bg(dot))
        .child(div().flex_1().min_w(0).truncate().text_color(t.foreground).child(k.key))
        .child(div().flex_none().text_size(12).text_color(dot).child(stateLabel(k.state))))
      .when(!!k.title, (el) => el.child(div().pl(14).truncate().text_size(12).text_color(t.muted).child(k.title ?? "")))
      .when(!!detail, (el) => el.child(div().pl(14).text_size(12).text_color(conflicts ? t.blocked : t.dim).child(detail)))
      .when(!!proposal, (el) => el.child(div().pl(14).text_size(12).text_color(t.dim).child(proposal)))
      .children((k.cleanup ?? []).map((c) => div().pl(14).text_size(12).text_color(t.dim).child(`not cleaned: ${c.thread}${c.note ? ` ${c.note}` : ""}`)))
      .when(buttons.length > 0, (el) => el.child(h_flex().pl(14).pt(2).gap(6).children(buttons)));
  }

  planBlock(t, plan) {
    const review = reviewText(plan.review);
    const withdrawn = plan.approval === "withdrawn";
    const waiting = !withdrawn && plan.halted === "not approved";
    const label = withdrawn ? "withdrawn" : waiting ? "waiting for approval" : (plan.halted ?? "approved");
    const count = reviewCount(plan);
    const status = `${label}${review ? ` · ${review}` : ""}${count ? ` · ${count}` : ""}`;
    const statusColour = waiting ? t.accent : plan.halted != null ? t.blocked : t.muted;
    const onBase = typeof plan.base_branch === "string";
    const head = h_flex().px(10).h(29).items_center().gap(8)
      .child(div().font_semibold().text_color(t.foreground).child(plan.id))
      .when(onBase, (el) => el.child(div().text_size(12).text_color(t.dim).child(`on ${plan.base_branch}`)))
      .child(div().flex_1().text_size(12).text_color(statusColour)
        .child(status));
    if (plan.finished || withdrawn) {
      const count = (s) => plan.tasks.filter((k) => k.state === s).length;
      const a = plan.acceptance;
      const acc = plan.finish?.checking ? "tasks finished, checking goal"
        : plan.finish?.unrun ? `acceptance claimed, not run; run \`hm plan acceptance ${plan.id}\``
        : acceptanceText(a);
      const gaps = (this.data.needs_you ?? []).find((n) => n.kind === "acceptance_gaps" && n.plan === plan.id);
      return h_flex().id(`plan-${plan.id}`).px(10).h(27).items_center().gap(8).text_size(12).text_color(t.dim)
        .child(div().child(plan.id))
        .when(onBase, (el) => el.child(div().child(`on ${plan.base_branch}`)))
        .child(div().text_color(plan.halted ? t.blocked : t.dim).child(status))
        .child(div().child(`${count("merged")} merged, ${count("cancelled")} cancelled`))
        .when(!!acc, (el) => el.child(div().child(acc)))
        .when(!!gaps, (el) => el.child(div().text_color(t.blocked).child(gaps.text)))
        .when(a != null, (el) => el.child(this.button(t, `acceptance-${plan.id}`, "Acceptance…", () => this.dialogFor("acceptance", { plan: plan.id, acceptance: a }, [680, 520]))))
        .when(typeof a?.dir === "string", (el) => el.child(this.button(t, `acceptance-peek-${plan.id}`, "Peek", () => openPane(`peek: acceptance of ${plan.id}`, terminalPane(this.folder), peekArgv(a.dir)))));
    }
    if (typeof plan.review_dir === "string" && plan.review_dir !== "")
      head.child(this.button(t, `review-peek-${plan.id}`, "Peek", () => openPane(`peek: review of ${plan.id}`, terminalPane(this.folder), peekArgv(plan.review_dir))));
    if ((plan.actions ?? []).includes("approve")) {
      if (plan.review?.state === "running") head.child(this.disabledButton(t, `approve-${plan.id}`, "Review running"));
      else head.child(this.button(t, `approve-${plan.id}`, needsAnyway(plan.review) ? "Approve anyway…" : "Approve…", () => this.dialogFor("approve", { plan: plan.id }, [620, 520]), true));
    }
    if ((plan.actions ?? []).includes("dismiss"))
      head.child(this.button(t, `dismiss-${plan.id}`, "Dismiss…", () => this.dialogFor("dismiss", { plan: plan.id, goal: plan.goal_first_line ?? null }, [520, 260])));
    return v_flex().id(`plan-${plan.id}`).border_t_1().border_color(t.border).child(head).children(plan.tasks.map((k) => this.taskRow(t, plan, k)));
  }

  // The Planning section: one row per planner run, above the plans.
  planningSection(t) {
    const rows = this.data.planning.map((r) => {
      const right = r.state === "running" ? elapsedText(r.started_at) : r.state;
      const goal = String(r.goal ?? "").split("\n")[0];
      return h_flex().id(`planning-${r.id}`).px(10).py(4).items_center().gap(8)
        .child(div().flex_1().min_w(0).truncate().text_color(t.foreground).child(goal))
        .child(div().flex_none().text_size(12).text_color(r.state === "failed" ? t.blocked : r.state === "running" ? t.working : t.muted).child(right))
        .when(typeof r.run_dir === "string" && r.run_dir !== "", (el) => el.child(this.button(t, `planning-peek-${r.id}`, "Peek",
          () => openPane(`peek: planner ${String(goal).slice(0, 40)}`, terminalPane(this.folder), peekArgv(r.run_dir)))))
        .when((r.actions ?? []).includes("dismiss"), (el) => el.child(this.button(t, `planning-details-${r.id}`, "Details…",
          () => this.dialogFor("planning", { run: r.id, state: r.state, questions: r.questions ?? [], reason: r.reason ?? null, goal_text: r.goal_text ?? "" }, [620, 460]))));
    });
    return v_flex().id("hm-planning").flex_none().max_h(160).border_t_1().border_color(t.border)
      .child(div().px(10).h(25).flex().items_center().font_semibold().child("Planning"))
      .child(v_flex().id("hm-planning-rows").min_h(0).overflow_y_scrollbar().children(rows));
  }

  supervisorRow(t) {
    const d = this.data;
    const parts = [];
    if (d.supervisor?.scope === "repository") parts.push([t.muted, "supervisor running"]);
    else if (d.supervisor?.scope === "plan") parts.push([t.muted, `supervisor: plan ${d.supervisor.plan} only`]);
    else if (!d.supervisor && !d.supervisor_needed) parts.push([t.muted, "no supervisor"]);
    if (d.supervisor?.stale === true) parts.push([t.blocked, "supervisor runs an older build of hm: restart it"]);
    if (d.supervisor_needed) parts.push([t.blocked, "supervisor needed: run hm work --watch"]);
    if (d.supervisor_waiting) parts.push([t.muted, "a supervisor is waiting"]);
    if (d.held) parts.push([t.blocked, "starts held"]);
    if (parts.length === 0) return null;
    return h_flex().id("hm-supervisor").px(10).pb(6).gap(10).flex_wrap().text_size(12)
      .children(parts.map(([c, text]) => div().text_color(c).child(text)));
  }

  needsYou(t) {
    const list = this.data.needs_you ?? [];
    if (list.length === 0) return div().id("hm-needs").flex_none().px(10).pb(6).text_color(t.muted).child("Nothing needs you.");
    const head = div().px(10).h(25).flex().items_center().font_semibold().child("Needs you");
    const rows = list.map((n) => {
      const group = n.kind === "ready" ? (this.data.ready ?? []).find((g) => g.plan === n.plan && g.members.includes(n.key)) : null;
      const plan = this.data.plans.find((p) => p.id === n.plan);
      const k = plan?.tasks.find((x) => x.key === n.key);
      const buttons = k ? ["cancel", "stop", "continue"].filter((a) => (n.actions ?? []).includes(a)).map((a) => this.button(t, `${a}-need-${n.id}`, ACTION_LABEL[a], () => this.taskDialog(a, plan, k))) : [];
      if (k && (n.actions ?? []).includes("amend"))
        buttons.unshift(this.button(t, `amend-need-${n.id}`, ACTION_LABEL.amend, () => this.dialogFor("amend", { plan: plan.id, key: k.key }, [680, 560])));
      if ((n.actions ?? []).includes("publish"))
        buttons.push(this.button(t, `publish-need-${n.id}`, "Publish…", () => this.dialogFor("pr", { key: n.key, run_dir: n.run_dir ?? null }, [720, 520]), true));
      if ((n.actions ?? []).includes("clean"))
        buttons.push(this.button(t, `clean-need-${n.id}`, "Clean up…", () => this.dialogFor("clean", { key: n.key, thread: n.thread, run_dir: n.run_dir ?? null, abandon: n.abandon === true }, [520, 340]), true));
      if (group?.merge_first) buttons.push(this.button(t, `ready-${n.id}`, "View pull request", () => exec("open", [group.merge_first]), true));
      if (typeof n.pr_url === "string" && n.pr_url !== "") buttons.push(this.button(t, `pr-${n.id}`, "View pull request", () => exec("open", [n.pr_url]), true));
      return v_flex().id(`need-${n.id}`).px(10).py(4).gap(3)
        .child(div().text_color(n.kind === "conflict" || (n.kind === "halted" && (n.halted === "changed" || n.halted === "does not load")) ? t.blocked : t.foreground).child(n.text))
        .when(buttons.length > 0, (el) => el.child(h_flex().gap(6).children(buttons)));
    });
    // The section is as tall as its rows as drawn, up to 220: the rows are a
    // scrolling child with no fixed or flexible height, so the layout decides.
    return v_flex().id("hm-needs").flex_none().max_h(220).child(head.flex_none())
      .child(v_flex().id("hm-needs-rows").min_h(0).overflow_y_scrollbar().children(rows));
  }

  render(cx) {
    if (this.dialog) return this.renderDialog(cx);
    const t = theme();
    if (this.error === NEWER_HM)
      return v_flex().id("hm-root").size_full().bg(t.chrome).text_size(13).child(div().px(10).py(8).text_color(t.blocked).child(NEWER_HM));
    const name = this.folder ? this.folder.split("/").filter(Boolean).pop() : "";
    const plans = this.data?.plans ?? [];
    const withdrawn = (p) => p.approval === "withdrawn";
    const active = plans.filter((p) => !p.finished && !withdrawn(p));
    const finished = plans.filter((p) => p.finished || withdrawn(p));
    const body = !this.folder ? "Focus a terminal in a repository."
      : this.error ? this.error
      : !this.data ? "Reading…"
      : plans.length === 0 ? "No plans here. Import one with `hm plan import <file>`."
      : null;
    return v_flex().id("hm-root").size_full().bg(t.chrome).text_size(13).text_color(t.foreground)
      .child(h_flex().h(33).px(10).items_center().gap(8)
        .child(div().font_semibold().child("hm"))
        .child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(name))
        .when(!!this.data && (this.data.actions ?? []).includes("hold"), (el) => el.child(this.button(t, "hold", ACTION_LABEL.hold, () => this.dialogFor("hold", {}, [480, 220]))))
        .when(!!this.data && (this.data.actions ?? []).includes("release"), (el) => el.child(this.button(t, "release", ACTION_LABEL.release, () => this.dialogFor("release", {}, [480, 220]))))
        .when(!!this.data && this.data.supervisor?.scope !== "repository" && !this.data.supervisor_waiting, (el) => el.child(this.button(t, "start-supervisor", "Start supervisor", () => startSupervisor(this.folder, terminalPane(this.folder)), true)))
        .when(!!this.folder, (el) => el.child(this.button(t, "backlog", typeof this.backlogOpen === "number" ? `Backlog (${this.backlogOpen})` : "Backlog", () => this.dialogFor("backlog", {}, [720, 560]))))
        .child(this.button(t, "refresh", "Refresh", (_e, cx) => this.refresh(cx))))
      .when(!!this.data, (el) => el.child(this.supervisorRow(t)).child(this.needsYou(t)))
      .when(!!this.data && Array.isArray(this.data.planning) && this.data.planning.length > 0, (el) => el.child(this.planningSection(t)))
      .child(body
        ? div().px(10).py(8).text_color(this.error ? t.blocked : t.muted).child(body)
        : v_flex().id("hm-plans").flex_1().min_h(0).overflow_y_scrollbar().children(active.map((p) => this.planBlock(t, p)))
          .when(active.length === 0, (el) => el.child(div().px(10).py(8).text_color(t.muted).child("No active plans."))))
      .when(!body && finished.length > 0, (el) => el.child(v_flex().id("hm-finished").flex_none().border_t_1().border_color(t.border)
        .child(h_flex().id("hm-finished-head").px(10).h(29).items_center().gap(6).text_size(12).text_color(t.muted).cursor_pointer()
          .hover((s) => s.bg(t.hover))
          .on_click((_e, cx) => {
            this.showFinished = !this.showFinished;
            cx.notify();
          })
          .child(div().w(10).child(this.showFinished ? "▾" : "▸"))
          .child(div().child(`Finished plans (${finished.length})`)))
        .when(this.showFinished, (el) => el.child(v_flex().id("hm-finished-list").max_h(160).overflow_y_scrollbar()
          .children(finished.map((p) => this.planBlock(t, p)))))));
  }

  // ---------------------------------------------------------------- dialogs

  initDialog(cx) {
    const p = props();
    this.text = null; // what the person reads before deciding
    this.preview = null; // the parsed preview whose digests confirm passes back
    this.result = null; // what the command said
    this.failed = false;
    this.running = false;
    this.showClosed = false; // backlog: also list closed entries
    this.entries = null; // backlog: the entries as hm printed them
    this.selected = p.entry ?? null; // backlog: the id of the entry shown in full, in place of the list
    this.handle = cx.focus_handle();
    this.handle.focus();
    if (checking()) return;
    if (p.dialog === "backlog") return this.loadBacklog(cx);
    if (p.dialog === "acceptance") {
      this.text = acceptanceLines(p.acceptance).join("\n");
      return;
    }
    cx.spawn(async (cx) => {
      try {
        if ((p.dialog === "pr"|| p.dialog === "clean") && !p.run_dir) {
          this.result = "hm gave no run folder for this entry; nothing was run.";
          this.failed = true;
        } else if (p.dialog === "pr") {
          const r = await hm(["pr", "--run-dir", p.run_dir, "--dry-run", "--json"], p.folder);
          if (r.code !== 0) this.fail(r);
          else {
            const d = JSON.parse(r.stdout);
            this.preview = d;
            const lines = [`Commit: ${d.commit}`];
            lines.push(`Destination: ${d.destination ? destLines(d.destination) : "none recorded"}`);
            if (d.base) lines.push(`Base: ${d.base}`);
            if (d.scan) lines.push(`Scan: ${typeof d.scan === "string" ? d.scan : JSON.stringify(d.scan)}`);
            lines.push("", `Title: ${d.title}`, "", d.body ?? "");
            this.text = lines.join("\n");
          }
        } else if (p.dialog === "approve") {
          const r = await hm(["plan", "preview", p.plan, "--repo", p.folder], p.folder);
          if (r.code !== 0) this.fail(r);
          else {
            const d = JSON.parse(r.stdout);
            this.preview = d;
            const lines = [];
            const context = approveContext(d);
            const reason = approveReason(d.review);
            if (reason) lines.push(reason, "");
            if (context.length) lines.push("Context (not part of what you approve):", ...context, "");
            if (typeof d.forecast?.summary === "string" && typeof d.forecast?.note === "string") lines.push(d.forecast.summary, d.forecast.note, "");
            if (Array.isArray(d.criteria) && d.criteria.length) {
              lines.push("Criteria (what you approve):");
              for (const c of d.criteria) {
                lines.push(`  ${c.id}  ${c.text}`);
                lines.push(Array.isArray(c.tasks) ? `    tasks: ${c.tasks.join(", ")}` : `    already: ${c.already}`);
              }
              lines.push("");
            }
            lines.push("Tasks:");
            for (const k of d.tasks) {
              lines.push(`  ${k.key}  ${k.title ?? ""}`);
              lines.push(`    needs: ${(k.needs ?? []).length ? k.needs.join(", ") : "none"}`);
              if (typeof k.forecast?.text === "string") lines.push(`    starts: ${k.forecast.text}`);
              for (const l of String(k.text ?? "").split("\n")) lines.push(`    ${l}`);
            }
            lines.push("", "Configuration:", ...String(d.config ?? "").split("\n").map((l) => `  ${l}`));
            lines.push("", "Destination:", `  remote: ${d.destination.remote}`, `  push_url: ${d.destination.push_url}`, `  repo: ${d.destination.repo}`, `  branch: ${d.destination.branch}`);
            this.text = lines.join("\n");
          }
        } else if (p.dialog === "amend") {
          const r = await hm(["plan", "amend", p.plan, p.key, "--preview", "--repo", p.folder], p.folder);
          if (r.code !== 0) this.fail(r);
          else {
            const d = JSON.parse(r.stdout);
            this.preview = d;
            const indent = (s) => String(s ?? "").split("\n").map((l) => `  ${l}`);
            this.text = [`Stalled attempt: ${d.attempt}`, "", "Before:", ...indent(d.before), "", "After:", ...indent(d.after)].join("\n");
          }
        } else if (p.dialog === "clean") {
          this.text = `Clean up after ${p.key}?\n\nThread: ${p.thread}\nRun folder: ${p.run_dir}\n\n`
            + (p.abandon
              ? `This attempt has no pull request, so hm clean will run with --abandon. It removes:\n  the worktree ${p.run_dir}/worktree\n  the local branch hm/${p.thread}\nNothing is removed on the remote.`
              : `hm clean checks that the pull request is merged at the approved commit, then removes:\n  the worktree ${p.run_dir}/worktree\n  the local branch hm/${p.thread}\n  the same branch on the remote`)
            + "\n\nThe run folder and its records are kept.";
        } else if (p.dialog === "planning") {
          const what = p.state === "questions" ? (p.questions ?? []).map(String) : [String(p.reason ?? "")];
          this.text = [...what, "", "Goal:", String(p.goal_text ?? "")].join("\n");
        } else if (p.dialog === "dismiss") {
          this.text = `Withdraw plan ${p.plan}${p.goal != null ? `: ${p.goal}` : ""}\n\nThis cannot be undone.`;
        } else if (p.dialog === "hold" || p.dialog === "release") {
          this.text = `${p.dialog === "hold" ? "Hold" : "Release"} starts in the repository ${p.folder}?\n\n`
            + (p.dialog === "hold" ? "No new task will start until you release." : "Tasks may start again.");
        } else {
          const verb = { cancel: "Cancel", stop: "Stop", continue: "Continue" }[p.dialog];
          const discard = p.dialog === "continue" && (p.proposal === "ready" || p.proposal === "running") ? "Continuing discards the rewording and runs the task as it is written now.\n\n" : "";
          this.text = `${discard}${verb} this task?\n\nRepository: ${p.folder}\nPlan: ${p.plan}\nTask: ${p.key}${p.title ? `  ${p.title}` : ""}\nState: ${stateLabel(p.state)}\nAttempt: ${p.attempt}\nApproval: ${p.approval}`
            + (p.dialog === "cancel" ? "\n\nPlanned tasks that need it will then need you. This cannot be undone." : "");
        }
      } catch (e) {
        this.result = String(e?.message ?? e);
        this.failed = true;
      }
      cx.notify();
    });
  }

  loadBacklog(cx) {
    const folder = props().folder;
    cx.spawn(async (cx) => {
      try {
        const r = await hm(["backlog", "list", "--json", "--repo", folder, ...(this.showClosed ? ["--all"] : [])], folder);
        if (r.code !== 0) this.fail(r);
        else {
          const d = JSON.parse(r.stdout);
          if (d?.version !== 1) {
            this.result = NEWER_HM;
            this.failed = true;
          } else {
            this.entries = d.entries;
            this.failed = false;
          }
        }
      } catch (e) {
        this.result = String(e?.message ?? e);
        this.failed = true;
      }
      cx.notify();
    });
  }

  backlogView(t) {
    const when = (s) => (s == null ? "none" : `${new Date(s * 1000).toISOString().slice(0, 16).replace("T", " ")}Z`);
    const toggle = h_flex().id("hm-backlog-switch").px(2).h(29).items_center().gap(6).text_size(12).text_color(t.muted).cursor_pointer()
      .hover((s) => s.bg(t.hover))
      .on_click((_e, cx) => {
        this.showClosed = !this.showClosed;
        this.selected = null;
        this.entries = null;
        this.failed = false;
        this.loadBacklog(cx);
        cx.notify();
      })
      .child(div().w(10).child(this.showClosed ? "▾" : "▸"))
      .child(div().child("Show closed entries"));
    if (this.failed) return v_flex().child(toggle).child(div().text_color(t.blocked).child(this.result));
    if (!this.entries) return v_flex().child(toggle).child(div().child("Reading…"));
    const e = this.entries.find((x) => x.id === this.selected);
    if (e) return this.backlogEntry(t, e, when);
    const view = v_flex().child(toggle);
    if (this.entries.length === 0) view.child(div().py(4).child("No open entries."));
    for (const e of this.entries) {
      // Two lines: the title in full, wrapped, and what kind of entry it is.
      view.child(h_flex().id(`hm-backlog-${e.id}`).px(4).py(4).items_start().gap(10).cursor_pointer()
        .border_t_1().border_color(t.border)
        .hover((s) => s.bg(t.hover))
        .on_click((_e, cx) => {
          this.selected = e.id;
          cx.notify();
        })
        .child(div().w(40).flex_none().text_color(t.muted).child(`#${e.id}`))
        .child(v_flex().flex_1().min_w(0).gap(1)
          .child(div().whitespace_normal().text_color(t.foreground).child(e.title))
          .child(div().text_size(11).text_color(e.severity === "serious" ? t.blocked : t.muted)
            .child([e.severity, `filed by ${e.filed_by}`, ...(this.showClosed ? [e.status] : [])].join(" · ")))));
    }
    return view;
  }

  // One entry in full, in place of the list.
  backlogEntry(t, e, when) {
    const back = h_flex().id("hm-backlog-back").px(2).h(29).items_center().gap(6).text_size(12).text_color(t.muted).cursor_pointer()
      .hover((s) => s.bg(t.hover))
      .on_click((_e, cx) => {
        this.selected = null;
        cx.notify();
      })
      .child(div().child("← All entries"));
    const facts = [`#${e.id}`, e.status, e.severity, `filed by ${e.filed_by}`, `created ${when(e.created)}`];
    if (e.closed != null) facts.push(`closed ${when(e.closed)}`);
    const more = [];
    if (e.source_run) more.push(`source run: ${e.source_run}`);
    if (e.source_key) more.push(`source key: ${e.source_key}`);
    if (e.commit) more.push(`commit: ${e.commit}`);
    if (e.note) more.push(`note: ${e.note}`);
    return v_flex().child(back)
      .child(div().mt(6).text_size(14).text_color(t.foreground).whitespace_normal().child(e.title))
      .child(div().mt(4).text_size(11).text_color(t.muted).whitespace_normal().child(facts.join(" · ")))
      .children(more.map((l) => div().text_size(11).text_color(t.muted).whitespace_normal().child(l)))
      .child(v_flex().id("hm-backlog-detail").mt(10).pt(8).gap(2).border_t_1().border_color(t.border)
        .children(String(e.detail ?? "").split("\n").map((l) => div().min_h(15).whitespace_normal().child(l))));
  }

  fail(r) {
    this.result = (r.stderr.trim() || r.stdout.trim() || `exit ${r.code}`);
    this.failed = true;
  }

  // The one place a person-only command is run: from the dialog's button.
  confirm(cx) {
    if (props().dialog === "backlog" || props().dialog === "acceptance") return;
    if (this.running || this.failed || this.text === null) return;
    const p = props();
    const v = this.preview;
    if ((p.dialog === "pr" || p.dialog === "approve" || p.dialog === "amend") && !v) return;
    const args = p.dialog === "pr" ? ["pr", "--run-dir", p.run_dir, "--expect-repo", p.folder, "--expect-commit", v.commit, "--expect-text", v.text_hash, ...(v.destination_hash != null ? ["--expect-destination", v.destination_hash] : [])]
      : p.dialog === "approve" ? ["plan", "approve", p.plan, "--repo", p.folder, "--expect-repo", p.folder, "--expect-plan", v.plan_hash, "--expect-config", v.config_hash, "--expect-destination", v.destination_hash]
      : p.dialog === "amend" ? ["plan", "amend", p.plan, p.key, "--approve", "--repo", p.folder, "--expect-repo", p.folder, "--expect-proposal", v.proposal, "--expect-plan", v.plan_hash, "--expect-config", v.config_hash, "--expect-destination", v.destination_hash]
      : p.dialog === "clean" ? ["clean", "--run-dir", p.run_dir, "--expect-repo", p.folder, ...(p.abandon ? ["--abandon"] : [])]
      : p.dialog === "planning" ? ["plan", "dismiss", p.run, "--repo", p.folder]
      : p.dialog === "dismiss" ? ["plan", "dismiss", p.plan, "--repo", p.folder]
      : p.dialog === "hold" || p.dialog === "release" ? [p.dialog, "--repo", p.folder, "--expect-repo", p.folder]
      : [p.dialog, p.plan, p.key, "--repo", p.folder, "--expect-repo", p.folder, "--expect-approval", p.approval, "--expect-attempt", String(p.attempt)];
    this.running = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await hm(args, p.folder);
        if (r.code === 0) {
          notify({ title: `hm ${args[0] === "plan" ? `plan ${args[1]}` : args[0]}`, body: r.stdout.trim(), level: "success" });
          setShared(DONE_KEY, String(Date.now()));
          if (p.dialog === "continue" || p.dialog === "release" || p.dialog === "approve" || p.dialog === "amend" || p.dialog === "cancel" || p.dialog === "pr") await this.startIfNeeded(p);
          return closeOverlay(p.overlay);
        }
        this.fail(r);
      } catch (e) {
        this.result = String(e?.message ?? e);
        this.failed = true;
      }
      this.running = false;
      cx.notify();
    });
  }

  // After a continue, release, approve, amend, cancel or pr dialog: start a supervisor if hm says one is needed.
  async startIfNeeded(p) {
    try {
      const r = await hm(["queue", "--json", "--repo", p.folder], p.folder);
      if (r.code === 0 && JSON.parse(r.stdout)?.supervisor_needed === true) startSupervisor(p.folder, p.pane);
    } catch (_e) {}
  }

  renderDialog(_cx) {
    const t = theme();
    const p = props() ?? {};
    const title = { pr: `Open a pull request for ${p.key}`, approve: `Approve plan ${p.plan}`, cancel: `Cancel ${p.key}`, stop: `Stop ${p.key}`, continue: `Continue ${p.key}`, amend: `Reword ${p.key}`, hold: "Hold starts", release: "Release starts", clean: `Clean up ${p.key}`, backlog: "Backlog", acceptance: `Acceptance of ${p.plan}`, planning: `Planner run ${p.run}`, dismiss: `Dismiss plan ${p.plan}` }[p.dialog] ?? "hm";
    const action = { pr: "Open pull request", approve: "Approve", cancel: "Cancel task", stop: "Stop task", continue: "Continue task", amend: "Approve rewording", hold: "Hold", release: "Release", clean: "Clean up", planning: "Dismiss", dismiss: "Dismiss" }[p.dialog] ?? "Confirm";
    const close = () => closeOverlay(props().overlay);
    const shown = this.failed ? this.result : this.text ?? "Reading…";
    const content = v_flex().gap(2).children(shown.split("\n").map((line) => div().min_h(15).child(line)));
    return v_flex().id("hm-dialog").track_focus(this.handle)
      .on_key_down((e, cx) => {
        if (e.key !== "escape") return;
        close();
        cx.stop_propagation();
      })
      .size_full().min_h(0).p(18).gap(12).rounded(8).bg(t.popover).text_size(13).text_color(t.foreground)
      .child(h_flex().items_center()
        .child(div().flex_1().text_size(16).font_semibold().child(title))
        .child(div().text_size(12).text_color(t.dim).child("Esc")))
      .child(div().id("hm-dialog-text").flex_1().min_h(0).overflow_y_scrollbar().text_color(this.failed && p.dialog !== "backlog" ? t.blocked : t.muted)
        .child(p.dialog === "backlog" ? this.backlogView(t) : content))
      .child(h_flex().justify_end().gap(8)
        .child(this.button(t, "dialog-no", "Close", close))
        .when(p.dialog !== "backlog" && p.dialog !== "acceptance" && !this.failed && this.text !== null, (el) => el.child(this.button(t, "dialog-yes", this.running ? "Working…" : action, (_e, cx) => this.confirm(cx), true))));
  }
}
