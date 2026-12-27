import { useState } from "react";
import { BookmarkIcon, ConfirmButton, Modal, CloseIcon, PlusIcon, ReadStatus, Skeleton, Working, WorkingBar, type UndoNotice } from "../ui";

interface View { id: number; name: string; words: string; fresh: number }
const EXAMPLES = ["Loading", "Empty", "Error", "Slow"] as const;

export function Saved({ onOpen, onStatus, onUndoNotice }: { onOpen: (words: string) => void; onStatus: (text: string) => void; onUndoNotice: (notice: UndoNotice) => void }) {
  const [views, setViews] = useState<readonly View[]>([{ id: 1, name: "Walks", words: "walk", fresh: 12 }, { id: 2, name: "Reports", words: "report", fresh: 0 }, { id: 3, name: "Night pictures", words: "night", fresh: 0 }]);
  const [adding, setAdding] = useState(false);
  const [example, setExample] = useState<typeof EXAMPLES[number]>("Loading");
  const [since] = useState(() => performance.now());
  return <div className="section-columns"><section className="panel panel-main">
    <div className="panel-heading"><h2>Saved searches</h2><button type="button" onClick={() => setAdding(true)}><PlusIcon size={16} />New saved search…</button></div>
    {views.length ? <ul className="member-list">{views.map(view => <li key={view.id} className="inventory-row"><BookmarkIcon size={18} /><div className="grow"><button type="button" className="link-button" onClick={() => onOpen(view.words)}>{view.name}</button><small>Items with “{view.words}”</small></div>
      {view.fresh > 0 && <span className="badge badge-accent">{view.fresh} new</span>}
      <div className="row-actions"><button type="button" onClick={() => onOpen(view.words)}>Open</button>
        <ConfirmButton label="Delete" variant="quiet" target={String(view.id)} description={`Delete the saved search “${view.name}”? The items stay.`} onConfirm={() => { setViews(views.filter(other => other !== view)); onUndoNotice({ message: `Deleted “${view.name}”.`, onUndo: () => setViews(views) }); }} /></div></li>)}</ul>
      : <p className="empty-note">No saved searches yet. Search for something, then press Save search.</p>}
  </section>
  <section className="panel"><h2>States of a list</h2>
    <div className="segmented-control" role="group" aria-label="State to show">{EXAMPLES.map(name => <button type="button" key={name} aria-pressed={example === name} onClick={() => setExample(name)}>{name}</button>)}</div>
    <div className="state-example">{example === "Loading" ? <Skeleton label="Loading." rows={5} />
      : example === "Empty" ? <div className="browse-state"><h2>No matching results</h2><p>Try a different search or remove a filter.</p><button type="button" className="primary-btn" onClick={() => onStatus("The filters are cleared.")}>Clear filters</button></div>
      : example === "Error" ? <ReadStatus error="The list could not be read, because the server did not answer." loading={false} stale retry={() => onStatus("Tried again.")} />
      : <><WorkingBar /><Working since={since}>Reading the list…</Working></>}</div></section>
  {adding && <AddDialog onClose={() => setAdding(false)} onAdd={(name, words) => { setViews([...views, { id: Date.now(), name, words, fresh: 0 }]); setAdding(false); onStatus(`Saved “${name}”.`); }} />}
  </div>;
}

function AddDialog({ onClose, onAdd }: { onClose: () => void; onAdd: (name: string, words: string) => void }) {
  const [name, setName] = useState(""), [words, setWords] = useState(""), [error, setError] = useState("");
  return <Modal className="app-dialog" aria-labelledby="add-title" onDismiss={onClose}>
    <div className="dialog-heading"><h2 id="add-title">New saved search</h2><button type="button" className="icon-button" aria-label="Close" title="Close" onClick={onClose}><CloseIcon size={18} /></button></div>
    <form onSubmit={e => { e.preventDefault(); if (name.trim() && words.trim()) onAdd(name.trim(), words.trim()); else setError("Enter a name and the words to search for."); }}>
      <div className="form-grid"><label>Name<input autoFocus value={name} onChange={e => setName(e.target.value)} /></label><label>Words<input value={words} onChange={e => setWords(e.target.value)} /></label></div>
      {error && <p role="alert">{error}</p>}
      <div className="dialog-actions"><button type="button" onClick={onClose}>Cancel</button><button type="submit" className="primary-btn">Save</button></div></form></Modal>;
}
