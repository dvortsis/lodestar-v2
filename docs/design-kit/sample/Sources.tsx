import { useState } from "react";
import { AlertIcon, ArchiveIcon, ArrowUpIcon, CheckIcon, ConfirmButton, DatabaseIcon, FileIcon, FileTextIcon, GridIcon, Hint, ImageIcon, openMenu, PathName, PathNamesContext, PauseIcon, PillSelect, PlayIcon, ProgressBar,
  SectionTabs, shortCount, SlidersIcon, tip, VideoIcon, type ProgressState, type UndoNotice } from "../ui";
import type { Counted, Source } from "./data";

const FILTERS = [["all", "All"], ["syncing", "Syncing"], ["stopped", "Stopped"], ["failed", "Problem"]] as const;
const KINDS: readonly (readonly [Counted, string, typeof ImageIcon])[] = [["images", "Images", ImageIcon], ["videos", "Videos", VideoIcon], ["documents", "Documents", FileTextIcon], ["archives", "Archives", ArchiveIcon], ["other", "Other", FileIcon]];
type Detail = "compact" | "standard" | "detailed";

/** A bar with its name, its share and its numbers in fixed columns, so that they line up from row to row. */
function Meter({ name, done, total, state, title }: { name: string; done: number; total: number; state: ProgressState; title?: string }) {
  const share = Math.floor(done / total * 100);
  return <div className="meter" title={title}><span className="meter-name" aria-hidden="true">{name}</span><ProgressBar value={done} max={total} state={state} label={name} />
    <b className="meter-share" aria-hidden="true">{done >= total ? <><CheckIcon size={14} />All</> : `${share}%`}</b>
    <span className="meter-count" aria-hidden="true">{done >= total ? shortCount(total) : <>{shortCount(done)} <i>of</i> {shortCount(total)}</>}</span>
    <span className="visually-hidden">{name}: {share}%, {done.toLocaleString()} of {total.toLocaleString()} items.</span></div>;
}
/** The place of a bar that has nothing to show, so that the other lines stay where they are when it comes. */
const NoMeter = ({ name }: { name: string }) => <div className="meter" data-none="" aria-hidden="true"><span className="meter-name">{name}</span><span className="progress" /><b className="meter-share">–</b></div>;

/** A row has the name on a line of its own, and all the rest below it, on the same bottom line. */
export function Sources({ sources, setSources, onStatus, onUndoNotice, onBrowse }: {
  sources: readonly Source[]; setSources: (sources: readonly Source[]) => void; onStatus: (text: string) => void; onUndoNotice: (notice: UndoNotice) => void; onBrowse: () => void;
}) {
  const [filter, setFilter] = useState("all"), [words, setWords] = useState(""), [detail, setDetail] = useState<Detail>("standard");
  const [open, setOpen] = useState<string | null>(null), [tab, setTab] = useState<"Settings" | "History">("Settings");
  const shown = sources.filter(source => (filter === "all" || source.state === filter) && source.name.includes(words.toLowerCase()));
  const update = (id: string, patch: Partial<Source>) => setSources(sources.map(source => source.id === id ? { ...source, ...patch } : source));
  function toggle(source: Source) {
    const on = source.state !== "syncing";
    update(source.id, on ? { state: "syncing", step: [0, Math.max(1, source.total - source.done)], fresh: 0 } : { state: "stopped" });
    onStatus(`${on ? "Started" : "Stopped"} ${source.name}.`);
  }
  return <section className="panel" aria-label="Your sources">
    <div className="queue-filters"><div className="segmented-control" role="group" aria-label="Show sources">{FILTERS.map(([id, label]) => { const count = sources.filter(source => id === "all" || source.state === id).length;
      return <button type="button" key={id} aria-pressed={filter === id} onClick={() => setFilter(id)}>{label}<span className="tab-count" data-zero={!count || undefined}>{count}</span></button>; })}</div>
      <div className="toolbar-end"><label className="list-search"><span className="visually-hidden">Search sources</span><input type="search" placeholder="Search your sources" value={words} onChange={e => setWords(e.target.value)} /></label>
        <PillSelect label="How much each source shows" text="View" value={detail} onChange={value => setDetail(value as Detail)}><option value="compact">Compact</option><option value="standard">Standard</option><option value="detailed">Detailed</option></PillSelect></div></div>
    {!shown.length && <div className="empty-note"><p>No source matches.</p><button type="button" onClick={() => { setFilter("all"); setWords(""); }}>Show all</button></div>}
    <PathNamesContext value={sources.map(source => source.name)}><ul className="member-list entity-list" data-detail={detail}>{shown.map(source => {
      const { id, name, state } = source, busy = state === "syncing", isOpen = open === id;
      const settings = () => setOpen(isOpen ? null : id);
      const whole = <Meter name="Source" done={source.done} total={source.total} state={source.done >= source.total ? "done" : busy ? "waiting" : "stopped"} title={tip("The whole source", ["Items read", source.done], ["Items in all", source.total])} />;
      return <li key={id} className="entity-item" data-open={isOpen || undefined} onContextMenu={e => openMenu(e, [
        { label: "Browse", icon: GridIcon, run: onBrowse }, { label: busy ? "Stop" : "Start", icon: busy ? PauseIcon : PlayIcon, run: () => toggle(source) }, { label: "Settings", icon: SlidersIcon, checked: isOpen, run: settings }, "separator",
        { label: "Read first", icon: ArrowUpIcon, disabled: sources[0] === source, why: "It is the first one already", run: () => setSources([source, ...sources.filter(other => other !== source)]) }], name)}>
        <div className="entity-main" onClick={e => { if (e.target instanceof Element && !e.target.closest("button, a, input")) onBrowse(); }}>
          <div className="entity-identity"><div className="entity-name inventory-row"><button type="button" className="link-button entity-open" onClick={onBrowse}><span className="visually-hidden">Browse </span><PathName name={name} more={[source.about, "Click to browse its items"]} /></button></div></div>
          {detail !== "compact" && <div className="entity-about">{detail === "detailed" && <p className="entity-description">{source.about}</p>}<p className="entity-origin">{source.origin}</p></div>}
          <div className="entity-status">{detail === "compact" ? <div className="entity-line">{state !== "ready" && <State source={source} />}{whole}</div> : <>
            <p className="entity-now">{state === "ready" ? <span className="tag"><CheckIcon size={14} />Up to date</span> : <State source={source} />}{busy && <span className="tag"><DatabaseIcon size={14} />Reads the newest first</span>}</p>
            <div className="entity-meters">{whole}{source.step ? <Meter name="This sync" done={source.step[0]} total={source.step[1]} state={busy ? "active" : state === "failed" ? "failed" : "stopped"} /> : <NoMeter name="This sync" />}</div>
            {state === "failed" && <p className="entity-problem"><AlertIcon size={16} /><span>The account refused the connection.</span><button type="button" className="link-button" onClick={() => toggle(source)}>Try again</button></p>}</>}</div>
          <ul className="entity-counts" aria-label={`Items of ${name}`}>{KINDS.map(([kind, label, Icon]) => { const count = source.counts[kind];
            return <li key={kind} data-none={!count || undefined} title={tip([label, count])}><Icon size={16} /><b>{count ? detail === "detailed" && count < 100_000 ? count.toLocaleString() : shortCount(count) : "–"}</b><span className="visually-hidden"> {label}</span>
              {kind === "images" && !!source.fresh && detail !== "compact" && <small>+{shortCount(source.fresh)}</small>}</li>; })}</ul>
          <div className="row-actions"><button type="button" className="group-toggle" title={busy ? "Stop" : "Start"} onClick={() => toggle(source)}>{busy ? <PauseIcon size={16} /> : <PlayIcon size={16} />}<span>{busy ? "Stop" : "Start"}</span></button>
            <button type="button" className="entity-settings" title="Settings" aria-expanded={isOpen} onClick={settings}><SlidersIcon size={16} /><span>Settings</span></button></div>
        </div>
        {isOpen && <div className="entity-panel"><SectionTabs label={`About ${name}`} tabs={["Settings", "History"] as const} value={tab} change={setTab}>
          {tab === "Settings" ? <><div className="setting-rows">
            <div className="setting-row"><div><label htmlFor={id + "often"}>Look for new items</label><p>By itself, while the app is open.</p></div><select id={id + "often"} defaultValue="15"><option value="5">Every 5 minutes</option><option value="15">Every 15 minutes</option><option value="0">Only when I start it</option></select></div>
            <div className="setting-row"><div><span className="hint-heading"><label htmlFor={id + "keep"}>Keep items for</label><Hint about="how long items are kept" lines={["Older items leave the library.", "Copies on this device stay."]} /></span><p>Empty keeps everything.</p></div><input id={id + "keep"} type="number" min="1" placeholder="Days" /></div></div>
            <div className="entity-panel-footer"><span className="grow muted">Changes are saved at once.</span>
              <ConfirmButton label="Remove source…" confirmLabel="Remove" target={id} description={`Remove ${name} and what was read from it? Copies on this device stay.`} onConfirm={() => { setSources(sources.filter(other => other !== source)); onUndoNotice({ message: `Removed ${name}.`, onUndo: () => setSources(sources) }); }} /></div></>
            : <table className="data-table"><thead><tr><th scope="col">Started</th><th scope="col" className="numeric">Items</th><th scope="col">Result</th></tr></thead><tbody>
              <tr><td>Today, 09:12</td><td className="numeric">18,400</td><td>Running</td></tr><tr><td>Yesterday, 21:40</td><td className="numeric">9,870</td><td>Completed</td></tr></tbody></table>}
        </SectionTabs></div>}
      </li>; })}</ul></PathNamesContext>
  </section>;
}
const State = ({ source: { state } }: { source: Source }) => <span className="state-pill" data-state={state === "syncing" ? "running" : state === "stopped" ? "paused" : "failed"}>{state === "syncing" ? "Syncing" : state === "stopped" ? "Stopped" : "Problem"}</span>;
