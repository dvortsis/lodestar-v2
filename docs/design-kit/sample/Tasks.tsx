import { useRef, useState } from "react";
import { AlertIcon, ask, CheckIcon, ChevronDownIcon, ClockIcon, copyText, DownloadIcon, formatBytes, ListIcon, MarkBox, MoreIcon, off, openMenu, openMenuBelow, PauseIcon, PillSelect, PlayIcon, plural, ProgressBar,
  RefreshIcon, RowToggle, SpeedLine, TrashIcon, type MenuEntries, type Speed, type UndoNotice } from "../ui";
import type { Task, TaskState as State } from "./data";

const WORDS: Record<State, string> = { running: "Running", queued: "Waiting", paused: "Paused", failed: "Failed", done: "Completed" };
/** Finished is what one expects, so it is plain text. Only the other states have a badge. */
export const TaskState = ({ state }: { state: State }) => state === "done" ? <span className="job-state muted">{WORDS.done}</span>
  : <span className="state-pill" data-state={state}>{WORDS[state]}</span>;
const GROUPS = [["now", "Now", ["running"]], ["next", "Next", ["queued", "paused"]], ["ended", "Ended", ["failed", "done"]]] as const;

export function Tasks({ tasks, setTasks, speed, paused, setPaused, onStatus, onUndoNotice }: {
  tasks: readonly Task[]; setTasks: (tasks: readonly Task[]) => void; speed: Speed; paused: boolean; setPaused: (on: boolean) => void; onStatus: (text: string) => void; onUndoNotice: (notice: UndoNotice) => void;
}) {
  const [filter, setFilter] = useState("all");
  const [words, setWords] = useState("");
  const [opened, setOpened] = useState<string | null>(null);
  const [atOnce, setAtOnce] = useState("1");
  const left = tasks.filter(task => ["running", "queued"].includes(task.state)), bytes = left.reduce((sum, task) => sum + task.bytes - task.done, 0);
  const minutes = speed.now ? Math.ceil(bytes / speed.now / 60) : null;
  const change = (id: string, patch: Partial<Task>, said: string) => { setTasks(tasks.map(task => task.id === id ? { ...task, ...patch } : task)); onStatus(said); };
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
  const lastPick = useRef<string | null>(null);
  const isOpen = (task: Task) => task.state !== "done" && task.state !== "failed";
  const without = (list: readonly Task[]) => tasks.filter(task => !list.some(({ id }) => id === task.id));
  /** Takes entries off the list and keeps the files. That can be undone, so it only asks when work has to be stopped for it. */
  function clear(list: readonly Task[]) {
    const open = list.filter(isOpen).length, one = list.length === 1, what = one ? list[0].name : plural(list.length, "task");
    const run = () => { setTasks(without(list)); setChosen(new Set()); onUndoNotice({ message: `Cleared ${what} from the list. No file is deleted.`, onUndo: () => setTasks(tasks) }); };
    if (!open) return run();
    ask({ title: `Clear ${one ? "this task" : what} from the list?`, action: "Clear from list", run,
      text: `${one ? `${what} has not finished and is stopped.` : open === list.length ? "None of them has finished. They are stopped." : `${open.toLocaleString()} of them ${open === 1 ? "has not finished and is" : "have not finished and are"} stopped.`} No file is deleted.` });
  }
  /** Erases for good, so it always asks and says how many files and how large. */
  function remove(list: readonly Task[]) {
    const files = list.filter(task => task.done > 0), size = formatBytes(files.reduce((sum, task) => sum + task.done, 0)), one = list.length === 1;
    ask({ title: `Delete ${one ? "this task" : plural(list.length, "task")}?`, action: files.length ? `Delete ${plural(files.length, "file")}` : "Delete", danger: true,
      text: <>{one && <><strong>{list[0].name}</strong>. </>}{files.length ? `${files.length === 1 ? "The file" : plural(files.length, "file")} (${size}) ${files.length === 1 ? "is" : "are"} deleted from this device and cannot be brought back.` : "Nothing of this is on this device."} {one ? "It leaves" : "All of them leave"} the list.</>,
      run: () => { setTasks(without(list)); setChosen(new Set()); onStatus(`Deleted ${one ? list[0].name : plural(list.length, "task")}.`); } });
  }
  function row(task: Task) {
    const { id, name, state } = task, percent = Math.floor(task.done / task.bytes * 100), open = opened === id;
    const entries: MenuEntries = [
      state === "running" && { label: "Pause", icon: PauseIcon, run: () => change(id, { state: "paused" }, `Paused ${name}.`) },
      (state === "paused" || state === "queued") && { label: "Start now", icon: PlayIcon, run: () => change(id, { state: "running" }, `Started ${name}.`) },
      state === "failed" && { label: "Try again", icon: RefreshIcon, run: () => change(id, { state: "queued", error: undefined }, `${name} waits for its turn.`) },
      { label: "Details", checked: open, run: () => setOpened(open ? null : id) }, "separator",
      { label: "Copy name", run: () => copyText(name) }, "separator",
      { label: "Clear from list", icon: ListIcon, run: () => clear([task]) }, { label: "Delete…", icon: TrashIcon, danger: true, run: () => remove([task]) }];
    return <li key={id} className="job-row queue-row" data-state={state === "done" ? "succeeded" : state} data-selected={chosen.has(id) || undefined} onContextMenu={e => openMenu(e, entries, name)}>
      <input type="checkbox" aria-label={`Select ${name}`} checked={chosen.has(id)} onChange={e => select(id, e.nativeEvent instanceof MouseEvent && e.nativeEvent.shiftKey)} />
      <span className="job-kind-icon" aria-hidden="true">{state === "running" ? <DownloadIcon size={18} /> : state === "failed" ? <AlertIcon size={18} /> : state === "done" ? <CheckIcon size={18} /> : state === "paused" ? <PauseIcon size={18} /> : <ClockIcon size={18} />}</span>
      <div className="job-identity"><strong title={name}>{name}</strong><small><span>{task.about}</span></small></div>
      <div className="job-progress">{state === "failed" || state === "done" ? null : task.done > 0 ? <><ProgressBar value={percent} state={state === "running" && !paused ? "active" : "paused"} label={`Progress of ${name}`} />
        <span className="progress-line"><span>{percent}% · {formatBytes(task.done)} of {formatBytes(task.bytes)}</span>{state === "running" && speed.now !== null && <span>{formatBytes(speed.now)}/s</span>}</span></> : <span>{formatBytes(task.bytes)}</span>}</div>
      <div className="job-actions">
        {state === "running" && <button type="button" className="icon-button" title="Pause" aria-label={`Pause ${name}`} onClick={() => change(id, { state: "paused" }, `Paused ${name}.`)}><PauseIcon size={16} /></button>}
        {state === "paused" && <button type="button" className="icon-button" title="Resume" aria-label={`Resume ${name}`} onClick={() => change(id, { state: "running" }, `Resumed ${name}.`)}><PlayIcon size={16} /></button>}
        {state === "failed" && <button type="button" aria-label={`Try ${name} again`} onClick={() => change(id, { state: "queued", error: undefined }, `${name} waits for its turn.`)}><RefreshIcon size={16} />Try again</button>}
        <button type="button" className="icon-button" title="More actions" aria-label={`More actions for ${name}`} aria-haspopup="menu" onClick={openMenuBelow}><MoreIcon size={16} /></button>
        <RowToggle label={`Details of ${name}`} open={open} onToggle={() => setOpened(open ? null : id)} /></div>
      {task.error && <p className="job-error" role="note"><AlertIcon size={16} /> {task.error}</p>}
      {open && <div className="job-details"><dl className="stat-grid"><div className="stat-row"><dt>Task</dt><dd>#{id}</dd></div><div className="stat-row"><dt>Size</dt><dd>{formatBytes(task.bytes)}</dd></div>
        <div className="stat-row"><dt>Attempts</dt><dd>1 of 5</dd></div></dl></div>}
    </li>;
  }
  const groups = GROUPS.map(([id, label, states]) => ({ id, label, rows: tasks.filter(task => (states as readonly State[]).includes(task.state) && task.name.toLowerCase().includes(words.toLowerCase())) }));
  const shown = groups.filter(group => (filter === "all" || filter === group.id) && group.rows.length);
  const visible = shown.flatMap(group => group.rows), selected = visible.filter(task => chosen.has(task.id)), ended = tasks.filter(task => !isOpen(task));
  /** With Shift, everything up to the last choice as well. */
  function select(id: string, range: boolean) {
    const on = !chosen.has(id), ids = visible.map(task => task.id), from = ids.indexOf(lastPick.current ?? id), to = ids.indexOf(id);
    const which = range && from >= 0 ? ids.slice(Math.min(from, to), Math.max(from, to) + 1) : [id];
    setChosen(new Set(on ? [...chosen, ...which] : [...chosen].filter(other => !which.includes(other))));
    lastPick.current = id;
  }
  const canPause = selected.filter(task => task.state === "running" || task.state === "queued");
  const clearEntries: MenuEntries = [
    ended.length > 0 && ended.length < tasks.length && { label: `Clear the ${ended.length} that have ended from the list`, icon: CheckIcon, run: () => clear(ended) },
    { label: `Clear all ${tasks.length} from the list`, icon: ListIcon, run: () => clear(tasks) }, "separator",
    { label: `Delete all ${tasks.length}…`, icon: TrashIcon, danger: true, run: () => remove(tasks) }];
  const pause = (text: string) => { setPaused(true); onStatus(text); };
  return <div className="workspace-section queue-page">
    <section className="panel queue-status" aria-label="State of the tasks" data-running={speed.now !== null || undefined}>
      <div className="queue-figures"><div className="queue-speed"><strong>{speed.now === null ? "0 B/s" : `${formatBytes(speed.now)}/s`}</strong><span><SpeedLine points={speed.points} /></span></div>
        <dl><div><dt>Time left</dt><dd>{minutes === null ? "–" : `${minutes} min`}</dd></div><div><dt>Left to do</dt><dd>{formatBytes(bytes)} <small>in {plural(left.length, "task")}</small></dd></div>
          <div><dt>This session</dt><dd>1.2 GB</dd></div><div><dt>Connections</dt><dd>4 <small>of 20</small></dd></div></dl></div>
      <div className="toolbar-row">
        {paused ? <button type="button" className="primary-btn" onClick={() => { setPaused(false); onStatus("Work goes on."); }}><PlayIcon size={16} />Resume all</button>
          : <span className="split-button" onContextMenu={e => openMenu(e, [{ label: "Until I resume it", icon: PauseIcon, run: () => pause("All work is paused.") }, "separator",
            { label: "For 1 hour", icon: ClockIcon, run: () => pause("Paused for 1 hour.") }], "Pause")}>
            <button type="button" onClick={() => pause("All work is paused.")}><PauseIcon size={16} />Pause all</button>
            <button type="button" className="icon-button" aria-label="Pause for a time" title="Pause for a time" aria-haspopup="menu" onClick={openMenuBelow}><ChevronDownIcon size={16} /></button></span>}
        <PillSelect label="Tasks at once" text="Tasks at once" icon={<DownloadIcon size={16} />} value={atOnce} onChange={setAtOnce}>{[1, 2, 3, 5].map(n => <option key={n}>{n}</option>)}</PillSelect>
        <span onContextMenu={e => tasks.length > 0 && openMenu(e, clearEntries, "Clear or delete all tasks")}><button type="button" aria-haspopup="menu" disabled={!tasks.length} {...off(!tasks.length && "Nothing is in the list")} onClick={openMenuBelow}>Clear or delete all<ChevronDownIcon size={16} /></button></span></div>
      {paused && <p className="queue-hold" role="status"><AlertIcon size={16} />Everything is paused. Nothing starts until you resume.</p>}
    </section>
    <section className="panel" aria-label="Tasks">
      <div className="queue-filters">
        <MarkBox mark={!selected.length ? "none" : selected.length === visible.length ? "all" : "some"} label="Select all tasks in the list" title="Select all" disabled={!visible.length} why={!visible.length && "Nothing is listed"} onChange={on => setChosen(new Set(on ? visible.map(task => task.id) : []))} />
        {/* With a selection, its actions take the place of the filters, so that the list does not move. */}
        {selected.length > 0 ? <div className="toolbar-row queue-selection" role="group" aria-label="Selected tasks"><strong role="status">{selected.length} selected</strong>
          {canPause.length > 0 && <button type="button" onClick={() => { setTasks(tasks.map(task => canPause.includes(task) ? { ...task, state: "paused" } : task)); onStatus(`Paused ${plural(canPause.length, "task")}.`); }}><PauseIcon size={16} />Pause</button>}
          <button type="button" title="Takes them off this list. The files stay." onClick={() => clear(selected)}><ListIcon size={16} />Clear from list</button>
          <button type="button" title="Deletes the files from this device" onClick={() => remove(selected)}><TrashIcon size={16} />Delete…</button>
          <button type="button" className="quiet-btn" onClick={() => setChosen(new Set())}>Deselect all</button></div>
        : <><div className="segmented-control" role="group" aria-label="Show tasks">{[{ id: "all", label: "All", rows: tasks }, ...groups].map(({ id, label, rows }) =>
          <button type="button" key={id} aria-pressed={filter === id} onClick={() => setFilter(id)}>{label}<span className="tab-count" data-zero={!rows.length || undefined}>{rows.length}</span></button>)}</div>
        <label className="list-search"><span className="visually-hidden">Search the tasks</span><input type="search" placeholder="Search the tasks" value={words} onChange={e => setWords(e.target.value)} /></label></>}</div>
      {!shown.length && (tasks.length ? <div className="empty-note"><p>No task matches.</p><button type="button" onClick={() => { setFilter("all"); setWords(""); }}>Show all</button></div> : <p className="empty-note">No tasks. Copy something from the library, and it shows here.</p>)}
      <ul className="job-list queue-list">{shown.flatMap(({ id, label, rows }) => [<li key={id} className="queue-section"><h2>{label} <span className="tab-count">{rows.length}</span></h2>
        {id === "ended" && <div className="row-inline"><button type="button" title="Takes them off this list. The files stay." onClick={() => clear(rows)}>Clear from list</button></div>}</li>, ...rows.map(row)])}</ul>
    </section>
  </div>;
}
