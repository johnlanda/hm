// hm: the plans of the repository the focused terminal is in, as `hm queue`
// shows them, with the steps only a person may take.
//
// The panel holds no logic of its own: it draws `hm queue --json` and runs
// `hm` commands. Approve, Open pull request and Cancel are click handlers
// behind a dialog and nothing else. They must never become mod commands,
// palette entries or keys: those can be run from a shell with `herdr-app do`,
// and these steps are for a person.
//
// The same file draws the dialogs: opened with props { dialog, ... }.

import { View, div } from "gpui-kit";
import { v_flex, h_flex, TextView } from "gpui-base";
import { exec, home, checking, focused, panes, theme, run, props, notify, openOverlay, closeOverlay, readTextFile } from "herdr";

const POLL_MS = 2000;
const REFRESH_EVERY = 3; // polls between refreshes when nothing else changed
const DONE = ["merged", "cancelled"];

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

// A merged task whose thread `hm clean` has not tidied away yet.
function needsClean(k) {
  return k.state === "merged" && k.cleaned === false && !!k.run_dir;
}

// Nothing left to do on the plan: every task merged or cancelled, and cleaned.
function isFinished(plan) {
  return plan.tasks.length > 0 && plan.tasks.every((k) => DONE.includes(k.state) && !needsClean(k));
}

function stateColor(t, state) {
  return { running: t.working, approved: t.accent, pr_open: t.accent, merged: t.done, needs_person: t.blocked }[state] ?? t.dim;
}

function stateLabel(state) {
  return { pr_open: "pull request open", needs_person: "needs you" }[state] ?? state;
}

export default class Hm extends View {
  init(_props, cx) {
    this.dialog = props()?.dialog ?? null;
    if (this.dialog) return this.initDialog(cx);
    this.cwd = null; // the last focused folder looked at
    this.folder = null; // the repository shown: the top of its working tree
    this.data = null; // parsed `hm queue --json`
    this.error = null;
    this.seen = {}; // "plan/key" -> state, for notifications
    this.ticks = 0;
    this.busy = false;
    this.showFinished = false;
    if (checking()) return;
    cx.timer.every(POLL_MS, (cx) => this.poll(cx));
    this.poll(cx);
  }

  // Runs with the window hidden too: that is when a toast is most use.
  // The panel follows focus only into a repository. Focus on a terminal
  // elsewhere (a log viewer, a shell at home) leaves the shown one in place.
  poll(cx) {
    this.ticks += 1;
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
        this.seen = {};
        this.refresh(cx);
      });
    } else if (this.ticks % REFRESH_EVERY === 0) this.refresh(cx);
  }

  refresh(cx) {
    if (this.busy || !this.folder) return cx.notify();
    this.busy = true;
    const folder = this.folder;
    cx.spawn(async (cx) => {
      try {
        const r = await hm(["queue", "--json", "--repo", folder], folder);
        if (folder !== this.folder) return;
        if (r.code === 0) {
          const data = JSON.parse(r.stdout);
          this.announce(data, folder);
          this.data = data;
          this.error = null;
        } else {
          this.data = null;
          this.error = r.stderr.trim() || "hm queue failed";
        }
      } catch (e) {
        this.data = null;
        this.error = String(e?.message ?? e);
      } finally {
        this.busy = false;
        cx.notify();
      }
    });
  }

  // A toast when a task starts to wait on the person. Nothing on first sight.
  announce(data, folder) {
    const first = Object.keys(this.seen).length === 0;
    const next = {};
    for (const p of data.plans) {
      for (const k of p.tasks) {
        const id = `${p.id}/${k.key}`;
        next[id] = k.state;
        if (first || this.seen[id] === k.state) continue;
        if (k.state === "approved") notify({ title: `hm: ${k.key} is approved`, body: "Read the pull request text and publish it.", level: "success" });
        if (k.state === "needs_person") notify({ title: `hm: ${k.key} needs you`, body: k.waits_on ?? "", level: "warning" });
      }
    }
    this.seen = next;
  }

  dialogFor(kind, extra, size) {
    openOverlay({ mod: "hm", kind: "dialog", modal: true, width: size[0], height: size[1], props: { dialog: kind, folder: this.folder, ...extra } });
  }

  button(t, id, label, onClick, strong) {
    return div().id(id).px(7).h(20).flex().items_center().rounded(5).text_size(11).cursor_pointer()
      .border_1().border_color(strong ? t.solid : t.input).bg(strong ? t.solid : t.raised)
      .text_color(strong ? t.solid_foreground : t.foreground)
      .hover((s) => s.opacity(0.85))
      .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
      .on_click(onClick).child(label);
  }

  taskRow(t, plan, k) {
    const id = `${plan.id}-${k.key}`;
    const buttons = [];
    if (k.state === "running" && k.run_dir)
      buttons.push(this.button(t, `log-${id}`, "Log", () => run("pane.split", { direction: "down", pane: terminalPane(this.folder), argv: ["tail", "-n", "200", "-f", `${k.run_dir}/supervisor.log`] })));
    if (k.state === "approved" && k.run_dir)
      buttons.push(this.button(t, `pr-${id}`, "Publish…", () => this.dialogFor("pr", { key: k.key, run_dir: k.run_dir }, [720, 0.8]), true));
    if (needsClean(k))
      buttons.push(this.button(t, `clean-${id}`, "Clean up…", () => this.dialogFor("clean", { key: k.key, thread: k.thread, run_dir: k.run_dir }, [520, 300]), true));
    if (k.pr_url) buttons.push(this.button(t, `open-${id}`, "View pull request", () => exec("open", [k.pr_url]), k.state === "pr_open"));
    if (!DONE.includes(k.state) && k.state !== "running")
      buttons.push(this.button(t, `cancel-${id}`, "Cancel…", () => this.dialogFor("cancel", { plan: plan.id, key: k.key }, [440, 220])));
    const rounds = k.blocking_per_round?.length ? `blocking per round: ${k.blocking_per_round.join(" → ")}` : null;
    const detail = [k.waits_on, rounds].filter(Boolean).join(" · ");
    return v_flex().id(`task-${id}`).px(10).py(6).gap(3).hover((s) => s.bg(t.hover))
      .child(h_flex().items_center().gap(7)
        .child(div().w(7).h(7).rounded(4).flex_none().bg(stateColor(t, k.state)))
        .child(div().flex_1().min_w(0).truncate().text_color(t.foreground).child(k.key))
        .child(div().flex_none().text_size(11).text_color(stateColor(t, k.state)).child(stateLabel(k.state))))
      .when(!!k.title, (el) => el.child(div().pl(14).truncate().text_size(11).text_color(t.muted).child(k.title ?? "")))
      .when(!!detail, (el) => el.child(div().pl(14).text_size(11).text_color(t.dim).child(detail)))
      .when(buttons.length > 0, (el) => el.child(h_flex().pl(14).pt(2).gap(6).children(buttons)));
  }

  planBlock(t, plan) {
    const open = plan.tasks.filter((k) => !DONE.includes(k.state));
    const head = h_flex().px(10).h(28).items_center().gap(8)
      .child(div().font_semibold().text_color(t.foreground).child(plan.id))
      .child(div().flex_1().text_size(11).text_color(plan.approval === "approved" ? t.muted : t.blocked)
        .child({ approved: "approved", not_approved: "not approved", changed: "changed since approval" }[plan.approval] ?? plan.approval));
    if (isFinished(plan)) {
      const count = (s) => plan.tasks.filter((k) => k.state === s).length;
      return h_flex().id(`plan-${plan.id}`).px(10).h(26).items_center().gap(8).text_size(11).text_color(t.dim)
        .child(div().child(plan.id))
        .child(div().child(`${count("merged")} merged, ${count("cancelled")} cancelled`));
    }
    if (plan.approval !== "approved")
      head.child(this.button(t, `approve-${plan.id}`, "Approve…", () => this.dialogFor("approve", { plan: plan.id, tasks: plan.tasks.map((k) => ({ key: k.key, title: k.title })) }, [560, 420]), true));
    else if (open.length > 0)
      // `hm work` also looks at pull requests, so it is offered while any
      // task is unfinished: "Check" when there is nothing left to start.
      head.child(this.button(t, `work-${plan.id}`, open.some((k) => k.state === "planned") ? "Run" : "Check", () => {
        run("pane.split", { direction: "down", pane: terminalPane(this.folder), argv: [program, "work", plan.id, "--repo", this.folder] });
      }));
    return v_flex().id(`plan-${plan.id}`).border_t_1().border_color(t.border).child(head).children(plan.tasks.map((k) => this.taskRow(t, plan, k)));
  }

  render(cx) {
    if (this.dialog) return this.renderDialog(cx);
    const t = theme();
    const name = this.folder ? this.folder.split("/").filter(Boolean).pop() : "";
    const plans = this.data?.plans ?? [];
    const active = plans.filter((p) => !isFinished(p));
    const finished = plans.filter(isFinished);
    const body = !this.folder ? "Focus a terminal in a repository."
      : this.error ? this.error
      : !this.data ? "Reading…"
      : plans.length === 0 ? "No plans here. Import one with `hm plan import <file>`."
      : null;
    return v_flex().id("hm-root").size_full().bg(t.chrome).text_size(12).text_color(t.foreground)
      .child(h_flex().h(32).px(10).items_center().gap(8)
        .child(div().font_semibold().child("hm"))
        .child(div().flex_1().min_w(0).truncate().text_color(t.muted).child(name))
        .child(this.button(t, "refresh", "Refresh", (_e, cx) => this.refresh(cx))))
      .child(body
        ? div().px(10).py(8).text_color(this.error ? t.blocked : t.muted).child(body)
        : v_flex().id("hm-plans").flex_1().min_h(0).overflow_y_scrollbar().children(active.map((p) => this.planBlock(t, p)))
          .when(active.length === 0, (el) => el.child(div().px(10).py(8).text_color(t.muted).child("No active plans."))))
      .when(!body && finished.length > 0, (el) => el.child(v_flex().id("hm-finished").flex_none().border_t_1().border_color(t.border)
        .child(h_flex().id("hm-finished-head").px(10).h(28).items_center().gap(6).text_size(11).text_color(t.muted).cursor_pointer()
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
    this.result = null; // what the command said
    this.failed = false;
    this.running = false;
    this.handle = cx.focus_handle();
    this.handle.focus();
    if (checking()) return;
    cx.spawn(async (cx) => {
      try {
        if (p.dialog === "pr") {
          const r = await hm(["pr", "--run-dir", p.run_dir, "--dry-run"], p.folder);
          this.text = r.code === 0 ? r.stdout : null;
          if (r.code !== 0) this.fail(r);
        } else if (p.dialog === "approve") {
          const config = (await readTextFile(`${p.folder}/.hm/config.yaml`)) ?? "";
          const at = config.indexOf("\npublish:");
          const publish = at < 0 ? "No `publish` section in .hm/config.yaml; hm will refuse." : config.slice(at + 1).trimEnd();
          this.text = "Tasks:\n" + p.tasks.map((k) => `  ${k.key}  ${k.title ?? ""}`).join("\n") + "\n\nDestination, from .hm/config.yaml (hm prints the resolved address when it approves):\n" + publish;
        } else if (p.dialog === "clean") {
          this.text = `Clean up after ${p.key}?\n\nhm clean checks that the pull request is merged at the approved commit, then removes:\n  the worktree ${p.run_dir}/worktree\n  the local branch hm/${p.thread}\n  the same branch on the remote\n\nThe run folder and its records are kept.`;
        } else {
          this.text = `Cancel ${p.key} of ${p.plan}? Planned tasks that need it will then need you. This cannot be undone.`;
        }
      } catch (e) {
        this.result = String(e?.message ?? e);
        this.failed = true;
      }
      cx.notify();
    });
  }

  fail(r) {
    this.result = (r.stderr.trim() || r.stdout.trim() || `exit ${r.code}`);
    this.failed = true;
  }

  // The one place a person-only command is run: from the dialog's button.
  confirm(cx) {
    if (this.running || this.failed || this.text === null) return;
    const p = props();
    const args = p.dialog === "pr" ? ["pr", "--run-dir", p.run_dir]
      : p.dialog === "approve" ? ["plan", "approve", p.plan, "--repo", p.folder]
      : p.dialog === "clean" ? ["clean", "--run-dir", p.run_dir]
      : ["cancel", p.plan, p.key, "--repo", p.folder];
    this.running = true;
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await hm(args, p.folder);
        if (r.code === 0) {
          notify({ title: `hm ${args[0] === "plan" ? "plan approve" : args[0]}`, body: r.stdout.trim(), level: "success" });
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

  renderDialog(_cx) {
    const t = theme();
    const p = props() ?? {};
    const title = { pr: `Open a pull request for ${p.key}`, approve: `Approve plan ${p.plan}`, cancel: `Cancel ${p.key}`, clean: `Clean up ${p.key}` }[p.dialog] ?? "hm";
    const action = { pr: "Open pull request", approve: "Approve", cancel: "Cancel task", clean: "Clean up" }[p.dialog] ?? "Confirm";
    const close = () => closeOverlay(props().overlay);
    const shown = this.failed ? this.result : this.text ?? "Reading…";
    const content = p.dialog === "pr" && !this.failed && this.text
      ? TextView.markdown("hm-pr-text", "```\n" + this.text.split("\n## Task")[0].trimEnd() + "\n```\n\n## Task" + (this.text.split("\n## Task").slice(1).join("\n## Task")))
      : v_flex().gap(2).children(shown.split("\n").map((line) => div().min_h(14).child(line)));
    return v_flex().id("hm-dialog").track_focus(this.handle)
      .on_key_down((e, cx) => {
        if (e.key !== "escape") return;
        close();
        cx.stop_propagation();
      })
      .size_full().min_h(0).p(18).gap(12).rounded(8).bg(t.popover).text_size(12).text_color(t.foreground)
      .child(h_flex().items_center()
        .child(div().flex_1().text_size(15).font_semibold().child(title))
        .child(div().text_size(11).text_color(t.dim).child("Esc")))
      .child(div().id("hm-dialog-text").flex_1().min_h(0).overflow_y_scrollbar().text_color(this.failed ? t.blocked : t.muted).child(content))
      .child(h_flex().justify_end().gap(8)
        .child(this.button(t, "dialog-no", "Close", close))
        .when(!this.failed && this.text !== null, (el) => el.child(this.button(t, "dialog-yes", this.running ? "Working…" : action, (_e, cx) => this.confirm(cx), true))));
  }
}
