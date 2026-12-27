import { useId, useRef, useState } from "react";
import { AlertIcon, ArrowDownIcon, ArrowUpIcon, CheckIcon, ChevronDownIcon, ChevronLeftIcon, ChevronRightIcon, CloseIcon, ConfirmButton, DownloadIcon, FileTextIcon, FilterIcon, Hint, ImageIcon, off, PillSelect,
  ProgressBar, RefreshIcon, SearchIcon, Skeleton, SpeedLine, tip, TrashIcon, UserIcon, type ProgressState } from "../ui";

const STATES: readonly ProgressState[] = ["active", "waiting", "paused", "stopped", "stalled", "failed", "done"];
const PEOPLE = ["Alex Park", "Kim Larsen", "Robin Diaz", "Sam Okafor"];

/** Every small part once, with its markup. Copy from here for a page that the other samples don't show. */
export function Parts({ onStatus }: { onStatus: (text: string) => void }) {
  const [saved, setSaved] = useState(false);
  const [reading, setReading] = useState(true), [order, setOrder] = useState(["Main account", "Backup account", "Shared folder"]);
  const [person, setPerson] = useState("Alex Park"), [draft, setDraft] = useState(""), [folds, setFolds] = useState(1), [question, setQuestion] = useState(false);
  const picker = useId();
  return <div className="parts">
    <section className="panel" aria-labelledby="p-buttons"><h2 id="p-buttons">Buttons</h2>
      <div className="row-inline"><button type="button" className="primary-btn" onClick={() => { setSaved(true); window.setTimeout(() => setSaved(false), 1500); }}>{saved ? <><CheckIcon size={16} />Saved</> : "Save"}</button>
        <button type="button">Cancel</button><button type="button" className="quiet-btn">Quiet</button><button type="button" className="icon-button" aria-label="Refresh" title="Refresh (r)"><RefreshIcon /></button>
        <button type="button" disabled {...off("Select an item first")}>Copy</button><button type="button" className="link-button">A link</button></div>
      <div className="row-inline"><ConfirmButton target="files" label="Delete…" confirmLabel="Delete 3 files" description="Delete 3 files from this device? This can’t be undone." onConfirm={() => onStatus("Deleted 3 files.")} />
        <button type="button" className="danger-btn"><TrashIcon size={16} />Danger</button>
        <PillSelect label="View" text="View" value="Standard" onChange={() => undefined}><option>Compact</option><option>Standard</option></PillSelect>
        <button type="button" className="pill" data-active=""><FilterIcon size={16} />Filters<span className="pill-count">2</span></button></div></section>

    <section className="panel" aria-labelledby="p-states"><h2 id="p-states">States and badges</h2>
      <div className="row-inline">{["running", "queued", "paused", "failed", "succeeded"].map(state => <span key={state} className="state-pill" data-state={state}>{state[0].toUpperCase() + state.slice(1)}</span>)}</div>
      <div className="row-inline"><span className="badge badge-accent">12 new</span><span className="badge badge-warning"><AlertIcon size={14} />Damaged</span><span className="badge badge-success">Added</span><span className="badge badge-info">Read only</span><span className="tag"><UserIcon size={14} />A plain fact</span>
        <span className="hint-heading">With an explanation <Hint about="this" lines={["For details that few people need.", "Never for a warning."]} /></span></div>
      <p role="alert">An error says what happened and what to do next.</p><p className="status-banner" role="status">A quiet line for the last result.</p></section>

    <section className="panel" aria-labelledby="p-progress"><h2 id="p-progress">Progress</h2>
      {STATES.map(state => <div className="meter" key={state} title={tip("Progress", ["State", state], ["Read", 6200], ["In all", 10_000])}><span className="meter-name">{state[0].toUpperCase() + state.slice(1)}</span><ProgressBar value={state === "done" ? 100 : 62} state={state} label={state} /><b className="meter-share">{state === "done" ? "100%" : "62%"}</b><span className="meter-count">6,200 <i>of</i> 10K</span></div>)}
      <SpeedLine points={[4, 5, 6, 5, 7, 9, 8, 8, 9, 10, 9].map((rate, i) => ({ x: i / 10, rate }))} /></section>

    <section className="panel" aria-labelledby="p-chips"><h2 id="p-chips">Chips and a searchable choice</h2>
      <div className="filter-chips" role="group" aria-label="Applied filters"><span className="chip chip-pair"><button type="button" popoverTarget={picker} title="Change the person">{person}</button><button type="button" aria-label={`Remove ${person}`} onClick={() => onStatus("Removed the filter.")}><CloseIcon size={14} /></button></span>
        <button type="button" className="chip">Last 7 days <CloseIcon size={14} /></button><button type="button" className="link-button">Clear all</button></div>
      <button type="button" className="pill" popoverTarget={picker}><UserIcon size={16} /><span className="pill-label">Person</span><span className="pill-value">{person}</span><ChevronDownIcon size={16} /></button>
      <section popover="auto" id={picker} className="panel browse-popover picker-popover" aria-label="Person"><form className="picker" onSubmit={e => e.preventDefault()}><label htmlFor={picker + "i"}>Person</label>
        <div className="picker-search"><input id={picker + "i"} type="search" value={draft} onChange={e => setDraft(e.target.value)} /><button type="submit" className="icon-button" aria-label="Search" title="Search"><SearchIcon size={16} /></button></div>
        <div className="picker-choices" role="group" aria-label="People">{PEOPLE.filter(name => name.toLowerCase().includes(draft.toLowerCase())).map(name => <button type="button" key={name} className="picker-choice" popoverTarget={picker} popoverTargetAction="hide" onClick={() => setPerson(name)}><span>{name}</span><small>{name.toLowerCase().replace(" ", ".")}@example.com</small></button>)}</div></form></section>
    </section>

    <section className="panel" aria-labelledby="p-order"><h2 id="p-order">An order that people set</h2><p className="muted">Drag a row, or use its arrows.</p><OrderList names={order} onChange={setOrder} /></section>

    <section className="panel" aria-labelledby="p-tiles"><h2 id="p-tiles">Tiles for several items</h2><div className="tile-row">{[1, 2, 3, 4, 24].map(count => <Collage key={count} count={count} />)}</div></section>

    <section className="panel" aria-labelledby="p-form"><h2 id="p-form">Fields</h2><form onSubmit={e => e.preventDefault()}><div className="form-grid"><label>Name<input defaultValue="Spring campaign" /></label><label>Kind<select><option>Images</option><option>Videos</option></select></label>
      <div className="field-pair"><label>From<input type="number" min={0} /></label><label>To<input type="number" min={0} /></label></div>
      <label>Folder<input aria-invalid="true" aria-describedby="folder-error" defaultValue="/no/such/folder" /></label><p role="alert" id="folder-error">This folder does not exist. Choose another one, or make it first.</p></div></form></section>

    <section className="panel" aria-labelledby="p-wait"><h2 id="p-wait">While something loads</h2><label className="check-row"><input type="checkbox" checked={reading} onChange={e => setReading(e.target.checked)} /> Show placeholders</label>
      {reading ? <Skeleton label="Loading." rows={3} /> : <div className="browse-state"><h2>Nothing here yet</h2><p>Say what would be here, and how to get the first one.</p><button type="button" className="primary-btn">Add the first one</button></div>}
      {reading && <div className="results-skeleton" aria-hidden="true"><span /><span /></div>}
      <span className="group-folds"><button type="button" className="link-button" disabled={!folds} onClick={() => setFolds(0)}>Close all groups</button><button type="button" className="link-button" disabled={!!folds} onClick={() => setFolds(1)}>Open all groups</button></span>
      <nav className="pagination" aria-label="Pages"><button type="button" disabled {...off("This is the first page")}><ChevronLeftIcon size={16} />Previous</button><span>Page 1 of 9</span><button type="button">Next<ChevronRightIcon size={16} /></button></nav></section>

    <section className="panel" aria-labelledby="p-bulk"><h2 id="p-bulk">A question in place of the buttons</h2>
      {question ? <div className="bulk-question"><p role="status">Copy 640 items (34 GB) to this device?</p><button type="button" className="primary-btn" onClick={() => { setQuestion(false); onStatus("Copies 640 items."); }}>Copy</button><button type="button" onClick={() => setQuestion(false)}>Cancel</button></div>
        : <button type="button" onClick={() => setQuestion(true)}><DownloadIcon size={16} />Copy everything…</button>}
      <dl className="stat-grid"><div className="stat-row"><dt>Items</dt><dd>640</dd></div><div className="stat-row"><dt>Size</dt><dd>34 GB</dd></div></dl></section>

    <section className="panel" aria-labelledby="p-auth"><h2 id="p-auth">Sign-in page</h2><p className="muted">It stands alone, before the frame is there.</p><SignIn onStatus={onStatus} /></section>
  </div>;
}

function OrderList({ names, onChange }: { names: readonly string[]; onChange: (names: string[]) => void }) {
  const [dragged, setDragged] = useState<string | null>(null), [over, setOver] = useState<string | null>(null), list = useRef<HTMLOListElement>(null);
  function move(name: string, to: number) {
    const next = names.filter(other => other !== name);
    next.splice(to, 0, name); onChange(next);
  }
  return <ol className="member-list order-list" ref={list} aria-label="Order">{names.map((name, index) => { const first = index === 0, last = index === names.length - 1;
    return <li key={name} draggable data-dragged={dragged === name || undefined} data-over={(over === name && dragged !== name) || undefined}
      onDragStart={e => { setDragged(name); e.dataTransfer.effectAllowed = "move"; }} onDragEnd={() => { setDragged(null); setOver(null); }} onDragOver={e => { if (dragged) { e.preventDefault(); setOver(name); } }} onDrop={e => { e.preventDefault(); if (dragged) move(dragged, index); }}>
      <span className="entity-place">{index + 1}</span><strong>{name}</strong><span className="row-actions">
        <button type="button" className="icon-button" aria-label={`Move ${name} up`} title="Move up" disabled={first} {...off(first && "Already at the top")} onClick={() => move(name, index - 1)}><ArrowUpIcon size={16} /></button>
        <button type="button" className="icon-button" aria-label={`Move ${name} down`} title="Move down" disabled={last} {...off(last && "Already at the bottom")} onClick={() => move(name, index + 1)}><ArrowDownIcon size={16} /></button></span></li>; })}</ol>;
}

/** The first picture is large, and what does not fit is a number. */
function Collage({ count }: { count: number }) {
  const extra = Math.max(0, count - 4);
    return <div className="collage" data-count={Math.min(4, count)} data-extra={extra || undefined}>{Array.from({ length: Math.min(4, count) }, (_, i) => <span key={i} className="media-tile"><span className="item-cover" data-medium={i === 1 ? "unidentified" : "images"}>{i === 1 ? <><FileTextIcon /><b>PDF</b></> : <ImageIcon />}</span></span>)}
    {extra > 0 && <span className="cover-extra">+{extra}</span>}</div>;
}

export function SignIn({ onStatus }: { onStatus: (text: string) => void }) {
  const [error, setError] = useState("");
  return <div className="auth-gate auth-layout panel"><div aria-hidden="true" className="auth-picture"><ImageIcon size={64} /></div><section><h1>Sign in</h1><p>Enter the password that you chose at the start.</p>
    <form onSubmit={e => { e.preventDefault(); if (new FormData(e.currentTarget).get("secret")) { setError(""); onStatus("Signed in."); } else setError("Enter your password."); }}>
      <label htmlFor="secret">Password</label><input id="secret" name="secret" type="password" autoComplete="current-password" aria-invalid={!!error} aria-describedby={error ? "secret-error" : undefined} onChange={() => setError("")} />
      {error && <p id="secret-error" role="alert">{error}</p>}<div className="auth-actions"><button type="submit" className="primary-btn">Sign in</button></div></form></section></div>;
}
