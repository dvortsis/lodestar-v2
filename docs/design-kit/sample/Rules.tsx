import { useRef, useState, type RefObject } from "react";
import { CollectionIcon, asText, CalendarIcon, copyOf, DatabaseIcon, DownloadIcon, EyeOffIcon, FileTextIcon, fits, formatBytes, LayersIcon, newCondition, newGroup, newWork, isChanged, plural, PlusIcon, RuleBuilder, Sentence, TrashIcon, UserIcon, wordsOf,
  type Group, type RuleAction, type RuleDraft, type RuleFields, type RulePalette, type RuleWork, type UndoNotice } from "../ui";
import { ITEMS, type Item } from "./data";

const unique = (values: readonly string[]) => [...new Set(values)];
const like = (values: readonly string[], typed: string) => values.filter(value => typed.toLowerCase().split(/\s+/).every(word => value.toLowerCase().includes(word))).map(value => ({ value }));
const PEOPLE = unique(ITEMS.map(item => item.owner)), ALBUMS = unique(ITEMS.map(item => item.album));

/** What a rule of this sample can look at. Your app has its own table, and the builder needs no change for it. */
const FIELDS: RuleFields = {
  name: { label: "Name", noun: "name", icon: FileTextIcon, input: "text", ops: ["contains", "not_contains", "is", "is_not"], placeholder: "Part of the name", missing: "Enter a part of the name." },
  person: { label: "Person", noun: "person", icon: UserIcon, input: "text", ops: ["is", "is_not", "contains", "not_contains"], placeholder: "Alex Park", missing: "Choose a person.", suggest: typed => like(PEOPLE, typed) },
  album: { label: "Album", noun: "album", icon: CollectionIcon, input: "text", ops: ["is", "is_not", "contains", "not_contains"], placeholder: "Coast walk", missing: "Choose an album.", suggest: typed => like(ALBUMS, typed) },
  kind: { label: "Type", noun: "type", icon: LayersIcon, input: "choice", choices: [["images", "Image"], ["videos", "Video"], ["documents", "Document"]] },
  size: { label: "Size", noun: "size", icon: DatabaseIcon, input: "number", units: [["MB", 1e6], ["GB", 1e9], ["KB", 1e3]], placeholder: "100" },
  added: { label: "Added", noun: "date", icon: CalendarIcon, input: "date", hint: "The day on which the item came into the library" },
};
const PALETTE: RulePalette = [{ title: "Item", fields: ["name", "kind", "size", "added"] }, { title: "Where it belongs", fields: ["person", "album"] }];
const ACTIONS: readonly RuleAction[] = [
  { id: "hide", label: "Hide", help: "Keeps matching items out of every list.", icon: EyeOffIcon },
  { id: "copy", label: "Copy", help: "Copies matching items to this device as they arrive.", icon: DownloadIcon },
  { id: "delete", label: "Delete", help: "Deletes the copies of matching items from this device.", icon: TrashIcon, danger: count => count === 0 ? null : {
    warning: "The copies that match now are deleted from this device when you save.", confirmLabel: "Save and delete copies",
    question: `Delete the copies of ${count === null ? "these items" : plural(count, "item")} from this device? They cannot be brought back.` } },
];

export interface Rule extends RuleDraft { id: string }
const condition = (field: string, patch: Parameters<typeof newCondition>[2]) => newCondition(FIELDS, field, patch);
export const RULES: readonly Rule[] = [
  { id: "1", action: "hide", enabled: true, exceptions: [], root: newGroup("all", [condition("kind", { values: ["videos"] }), condition("size", { op: "at_least", values: ["200"] })]) },
  { id: "2", action: "copy", enabled: false, exceptions: [{ id: "10", name: "Product tour 01.mp4" }], root: newGroup("all", [condition("person", { values: ["Alex Park", "Kim Larsen"] }),
    newGroup("any", [condition("album", { values: ["Coast walk"] }), condition("name", { values: ["report"] })])]) },
];
const read = (item: Item) => (field: string) => ({ name: item.name, person: item.owner, album: item.album, kind: item.kind, size: item.bytes, added: item.at })[field] ?? null;
/** Stands for the server, which counts and takes a moment. */
const count = async (root: Group) => {
  await new Promise(done => window.setTimeout(done, 250));
  const found = ITEMS.filter(item => fits(FIELDS, root, read(item)));
  return { count: found.length, samples: found.slice(0, 5).map(item => ({ id: item.id, name: item.name, about: `${item.owner} · ${formatBytes(item.bytes)}` })) };
};
const search = async (typed: string) => ITEMS.filter(item => item.name.toLowerCase().includes(typed.toLowerCase())).slice(0, 8).map(({ id, name, owner }) => ({ id, name, about: owner }));

export function Rules({ rules, setRules, desk, onStatus, onUndoNotice, onReturn }: {
  rules: readonly Rule[]; setRules: (rules: readonly Rule[]) => void;
  /** Keeps the rule that is being made while another page is shown. */
  desk: RefObject<RuleWork | null>;
  onStatus: (text: string) => void; onUndoNotice: (notice: UndoNotice) => void;
  /** Comes back to this page, for a rule that is taken up again later. */
  onReturn: () => void;
}) {
  const [work, setWork] = useState(desk.current);
  const [fresh, setFresh] = useState<string | null>(null);
  const newRule = useRef<HTMLButtonElement>(null);
  function show(next: RuleWork | null) { desk.current = next; setWork(next); }
  function close() {
    const left = desk.current;
    show(null);
    // Nothing that took work is lost without a way back.
    if (left && isChanged(left)) onUndoNotice({ message: left.id ? "Your changes to the rule were not saved." : "The new rule was not saved.", undoLabel: "Go back to it", onUndo: () => { show(left); onReturn(); } });
    window.setTimeout(() => newRule.current?.focus(), 0);
  }
  if (work) return <RuleBuilder key={work.key} fields={FIELDS} palette={PALETTE} actions={ACTIONS} noun={["item", "items"]} example="500 MB, 2024, video, a name" {...{ work, count, search }}
    onDraft={draft => { desk.current = { ...work, draft }; }} onClose={close}
    onSave={draft => {
      const id = work.id ?? String(Date.now());
      setRules(work.id ? rules.map(rule => rule.id === id ? { ...draft, id } : rule) : [...rules, { ...draft, id }]);
      setFresh(id); show(null);
      onStatus(work.id ? "The rule is saved." : "The rule is created.");
    }} />;
  return <section className="panel"><div className="panel-heading"><h2>Your rules</h2>
      <button type="button" ref={newRule} className="primary-btn" onClick={() => { setFresh(null); show(newWork({ action: "hide", root: newGroup(), enabled: true, exceptions: [] })); }}><PlusIcon size={16} />New rule</button></div>
    <p className="panel-lead">A rule hides, copies or deletes items as they arrive. You put it together from parts.</p>
    {rules.length === 0 && <p className="empty-note">No rules yet. Press New rule to make the first one.</p>}
    {rules.length > 0 && <ul className="member-list">{rules.map(rule => { const words = wordsOf(FIELDS, rule.root), label = ACTIONS.find(({ id }) => id === rule.action)!.label, name = `${label} items whose ${asText(words)}`;
      return <li key={rule.id} className="rule-card" data-off={!rule.enabled || undefined} data-fresh={rule.id === fresh || undefined}><div className="rule-head">
        <div className="grow"><h3>{label} items whose <Sentence words={words} /></h3>
          <small className="muted">{[rule.enabled ? "On" : "Off", rule.exceptions.length > 0 && `Except ${rule.exceptions.map(entry => entry.name).join(", ")}`].filter(Boolean).join(" · ")}</small></div>
        <div className="row-actions">
          <button type="button" aria-label={`Edit: ${name}`} onClick={() => { const { id, ...draft } = rule; setFresh(null); show(newWork({ ...draft, root: copyOf(draft.root) as Group }, id)); }}>Edit</button>
          <button type="button" aria-label={`Turn ${rule.enabled ? "off" : "on"}: ${name}`} onClick={() => { setRules(rules.map(other => other === rule ? { ...rule, enabled: !rule.enabled } : other)); onStatus(`The rule is ${rule.enabled ? "off" : "on"}.`); }}>{rule.enabled ? "Turn off" : "Turn on"}</button>
          <button type="button" className="quiet-btn" aria-label={`Delete: ${name}`} onClick={() => { setRules(rules.filter(other => other !== rule)); onUndoNotice({ message: "Deleted the rule.", onUndo: () => setRules(rules) }); }}>Delete</button></div></div></li>; })}</ul>}
  </section>;
}
