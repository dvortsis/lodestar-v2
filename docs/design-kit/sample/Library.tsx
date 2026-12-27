import { useEffect, useId, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type MouseEvent } from "react";
import { AlertIcon, BookmarkIcon, CalendarIcon, CheckCircleIcon, ChevronDownIcon, ChevronLeftIcon, ChevronRightIcon, ChevronUpIcon, CloseIcon, copyText, DatabaseIcon, DownloadIcon, ExternalIcon, FileTextIcon, FilterIcon,
  FolderIcon, formatBytes, formatTime, GalleryIcon, GridIcon, IconMenu, ignoreKey, ImageIcon, InfoIcon, LayersIcon, ListIcon, LongList, MarkBox, MenuChoices, Modal, MoreIcon, off, openMenu, openMenuBelow, PanelRightIcon,
  PillSelect, PlayIcon, plural, relativeAge, ResizeHandle, SectionTabs, shortCount, ShieldIcon, SlidersIcon, SortEditor, SortIcon, sortSummary, STORAGE_PREFIX, TreeIcon, useSingleKeyShortcuts, useStored, parseSize,
  UserIcon, VideoIcon, type MenuEntries, type SortKey, type UndoNotice } from "../ui";
import { ITEMS, type Item, type Kind } from "./data";

type View = "grid" | "gallery" | "details" | "tree";
type Heading = { heading: string; items: readonly Item[]; closed: boolean };
type Entry = Item | Heading;
const VIEWS = [{ id: "grid", label: "Grid", icon: GridIcon }, { id: "gallery", label: "Gallery", icon: GalleryIcon }, { id: "details", label: "List", icon: ListIcon }, { id: "tree", label: "Tree", icon: TreeIcon }] as const;
const TABS = [{ id: "all", label: "All", icon: GridIcon }, { id: "images", label: "Images", icon: ImageIcon }, { id: "videos", label: "Videos", icon: VideoIcon }, { id: "documents", label: "Documents", icon: FileTextIcon }] as const;
const SORTS = [{ id: "at", label: "Date", asc: "Oldest", desc: "Newest" }, { id: "name", label: "Name", asc: "A–Z", desc: "Z–A" }, { id: "bytes", label: "Size", asc: "Smallest", desc: "Largest" }, { id: "owner", label: "Person", asc: "A–Z", desc: "Z–A" }] as const;
const COLUMNS = [{ id: "select", label: "Select" }, { id: "name", label: "Name", sort: "name" }, { id: "type", label: "Type" }, { id: "size", label: "Size", sort: "bytes" }, { id: "date", label: "Date", sort: "at" }, { id: "owner", label: "Person", sort: "owner" }, { id: "status", label: "Status" }, { id: "actions", label: "Actions" }] as const;
const isHeading = (entry: Entry): entry is Heading => "heading" in entry;
const keyOf = (entry: Entry) => isHeading(entry) ? "group/" + entry.heading : entry.id;
const typeOf = (item: Item) => item.name.split(".").at(-1)!.toUpperCase();
const sum = (items: readonly Item[]) => formatBytes(items.reduce((total, item) => total + item.bytes, 0));

/** Stands for a preview. It keeps its place before the picture is there, so that nothing moves. */
function Picture({ item, inPane = false }: { item: Item; inPane?: boolean }) {
  if (item.kind === "images") return <span className="media-tile" data-medium="images"><span className="item-cover" style={{ background: `radial-gradient(circle at 72% 26%, hsl(${item.hue + 40} 90% 82%) 0 9%, transparent 10%), linear-gradient(168deg, hsl(${item.hue} 60% 72%) 52%, hsl(${item.hue + 120} 34% 40%) 52.5% 72%, hsl(${item.hue + 140} 40% 27%) 72.5%)` }} /></span>;
  return <span className="media-tile" data-medium={item.kind}><span className={inPane ? "item-cover inspector-tile" : "item-cover"} data-medium={item.kind === "videos" ? "videos" : "unidentified"}>
    {item.kind === "videos" ? <span className="play-glyph"><PlayIcon /></span> : <><FileTextIcon /><b>{typeOf(item)}</b></>}</span>{item.kind === "videos" && <span className="badge tile-badge tile-length">12:0{item.hue % 10}</span>}</span>;
}

/** Everything the page "Library" puts into the frame: its menu bar, its details panel and its list. */
export function useLibrary({ onStatus, onUndoNotice, onExport, refreshing }: { onStatus: (text: string) => void; onUndoNotice: (notice: UndoNotice) => void; onExport: () => void; refreshing: boolean }) {
  const [phrase, setPhrase] = useState(""), [kind, setKind] = useState<"all" | Kind>("all"), [owner, setOwner] = useState(""), [days, setDays] = useState("");
  const [damaged, setDamaged] = useState(false), [group, setGroup] = useState("album"), [closed, setClosed] = useState<ReadonlySet<string>>(new Set());
  const [view, setView] = useStored<View>(`${STORAGE_PREFIX}.view`, stored => VIEWS.find(({ id }) => id === stored)?.id ?? "grid");
  const [size, setSize] = useStored(`${STORAGE_PREFIX}.thumbnailSize`, stored => Number(stored) || 236);
  const [sorting, setSorting] = useState<readonly SortKey[]>([{ field: "at", direction: "desc" }]);
  const [removed, setRemoved] = useState<ReadonlySet<string>>(new Set());
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set()), [active, setActive] = useState("1"), [viewing, setViewing] = useState<Item | null>(null);
  const [inspectorOpen, setInspectorOpen] = useState(false), [toolbarCollapsed, setToolbarCollapsed] = useStored(`${STORAGE_PREFIX}.toolbarCollapsed`, stored => stored === "true");
  const [openedAlbum, setOpenedAlbum] = useState<string | null>(null);
  const ids = { filter: useId(), sort: useId(), view: useId() };

  const matching = useMemo(() => ITEMS.filter(item => !removed.has(item.id) && (item.name + " " + item.owner).toLowerCase().includes(phrase.toLowerCase()) && (!owner || item.owner === owner)
    && (!days || Date.now() - item.at < Number(days) * 86_400_000) && (!damaged || !item.problem) && (!openedAlbum || item.album === openedAlbum)), [removed, phrase, owner, days, damaged, openedAlbum]);
  const items = useMemo(() => matching.filter(item => kind === "all" || item.kind === kind).sort((a, b) => {
    for (const { field, direction } of sorting) {
      const x = a[field as "at"], y = b[field as "at"];
      if (x !== y) return (x < y ? -1 : 1) * (direction === "asc" ? 1 : -1);
    }
    return 0;
  }), [matching, kind, sorting]);
  const entries = useMemo<readonly Entry[]>(() => {
    if (view === "tree" || (group && !openedAlbum)) {
      const field = group === "owner" ? "owner" : "album";
      return [...Map.groupBy(items, item => item[field])].flatMap(([heading, items]) => { const shut = closed.has(heading) !== (view === "tree"); return [{ heading, items, closed: shut }, ...shut ? [] : items]; });
    }
    return items;
  }, [items, group, closed, view, openedAlbum]);
  const drawn = useMemo(() => entries.filter((entry): entry is Item => !isHeading(entry)), [entries]);
  const current = ITEMS.find(item => item.id === active) ?? null;
  const filters = Number(damaged) + Number(!!owner);
  const constrained = !!(phrase || owner || days || damaged);
  const summary = `${plural(items.length, "item")} in the list`;
  const clearAll = () => { setPhrase(""); setOwner(""); setDays(""); setDamaged(false); };
  const sortBy = (key: SortKey) => setSorting([key]);
  const copy = (count: number) => onStatus(`${plural(count, "item")} will be copied. See Tasks.`);
  /** It can be undone, so it asks no question. */
  function hide(which: readonly string[]) {
    const before = removed;
    setRemoved(new Set([...removed, ...which])); setSelected(new Set());
    onUndoNotice({ message: `Hid ${plural(which.length, "item")}.`, onUndo: () => setRemoved(before) });
  }

  // Each control is written once. The menu bar and its icon menus only arrange them differently.
  const ages = <PillSelect label="Added within" icon={<CalendarIcon size={16} />} active={!!days} value={days} onChange={setDays}><option value="">Any age</option><option value="1">Last day</option><option value="7">Last 7 days</option><option value="30">Last 30 days</option></PillSelect>;
  const grouping = <PillSelect label="Group by" text="Group by" icon={<LayersIcon size={16} />} active={!!group} value={group} onChange={setGroup}><option value="">None</option><option value="album">Album</option><option value="owner">Person</option></PillSelect>;
  const filterFields = <><label>Person <select value={owner} onChange={e => setOwner(e.target.value)}><option value="">Anyone</option>{[...new Set(ITEMS.map(item => item.owner))].map(name => <option key={name}>{name}</option>)}</select></label>
    <label className="check-row"><input type="checkbox" checked={damaged} onChange={e => setDamaged(e.target.checked)} /> Hide damaged items</label></>;
  const sortEditor = <SortEditor fields={SORTS} keys={sorting} onChange={setSorting} />;
  const sizeSlider = <label className="size-slider"><b>Picture size <span>{size} px</span></b><span><ImageIcon size={16} /><input type="range" min="160" max="340" value={size} aria-valuetext={`${size} pixels`} onChange={e => setSize(e.target.valueAsNumber)} /><ImageIcon size={20} /></span></label>;
  const counts = Object.fromEntries(TABS.map(({ id }) => [id, matching.filter(item => id === "all" || item.kind === id).length]));
  const chip = (words: string, remove: () => void) => <button type="button" className="chip" key={words} aria-label={`Remove ${words}`} onClick={remove}>{words} <CloseIcon size={14} /></button>;
  const chips = constrained && <div className="filter-chips" aria-label="Applied filters" role="group">{phrase && chip(`“${phrase}”`, () => setPhrase(""))}{owner && chip(owner, () => setOwner(""))}{days && chip(days === "1" ? "Last day" : `Last ${days} days`, () => setDays(""))}{damaged && chip("Damaged items hidden", () => setDamaged(false))}
    <button type="button" className="link-button" onClick={clearAll}>Clear all</button></div>;
  const save = () => onStatus("The search is saved. See Saved views.");
  const detailsButton = <button type="button" className="icon-button" aria-label="Details" aria-keyshortcuts="i" aria-expanded={inspectorOpen} title="Details panel (i)" onClick={() => setInspectorOpen(!inspectorOpen)}><PanelRightIcon /></button>;
  const barToggle = <button type="button" className="icon-button" data-toolbar-toggle="" aria-keyshortcuts="t" aria-expanded={!toolbarCollapsed} aria-label={toolbarCollapsed ? "Show the full menu bar" : "Collapse the menu bar"}
    title={toolbarCollapsed ? "Show the full menu bar (t)" : "Collapse the menu bar into icons at the top (t)"} onClick={() => setToolbarCollapsed(!toolbarCollapsed)}>{toolbarCollapsed ? <ChevronDownIcon /> : <ChevronUpIcon />}</button>;
  const aside = toolbarCollapsed ? undefined : <div className="page-tools"><div className="view-controls">
    <button type="button" className="pill save-search" title="Save this search" onClick={save}><BookmarkIcon size={16} /><span>Save search</span></button>
    {(view === "grid" || view === "gallery") && <><button type="button" className="icon-button view-options-button" popoverTarget={ids.view} aria-label="View options" title="View options"><SlidersIcon /></button>
      <section popover="auto" id={ids.view} className="panel browse-popover" aria-label="View options"><h3>View options</h3>{sizeSlider}</section></>}
    <div className="view-toggles" role="group" aria-label="View">{VIEWS.map(({ id, label, icon: Icon }) => <button type="button" key={id} aria-label={label} title={label} aria-pressed={view === id} onClick={() => setView(id)}><Icon /><span className="wide-label">{label}</span></button>)}</div>
    {detailsButton}{barToggle}</div></div>;
  const toolbar = <div className="page-toolbar">{!toolbarCollapsed && <div className="query-controls">
    <Tabs value={kind} onChange={setKind} counts={counts} />
    <div className="toolbar-row filter-row">{ages}
      <button type="button" className="pill" popoverTarget={ids.filter} data-active={filters > 0 || undefined}><FilterIcon size={16} />Filters{filters > 0 && <span className="pill-count">{filters}</span>}</button>
      <section popover="auto" id={ids.filter} className="panel browse-popover" aria-label="Filters"><h3>Filters</h3>{filterFields}</section>
      <div className="toolbar-end">{view !== "tree" && !openedAlbum && grouping}
        <button type="button" className="pill" popoverTarget={ids.sort}><SortIcon size={16} /><span className="pill-label">Sort</span><span className="pill-value">{sortSummary(SORTS, sorting)}</span><ChevronDownIcon size={16} /></button>
        <section popover="auto" id={ids.sort} className="panel browse-popover sort-popover" aria-label="Sort"><h3>Sort</h3>{sortEditor}</section></div></div>
    {chips}</div>}</div>;
  const topTools = !toolbarCollapsed ? undefined : <div className="top-tools"><div className="icon-menus" role="group" aria-label="Library controls">
    <IconMenu label="Type" icon={<ImageIcon />}><MenuChoices label="Type" value={kind} onChange={setKind} choices={TABS.map(tab => ({ ...tab, count: shortCount(counts[tab.id]) }))} /></IconMenu>
    <IconMenu label="View" icon={<GridIcon />}><MenuChoices label="View" value={view} choices={VIEWS} onChange={setView} />{sizeSlider}</IconMenu>
    <IconMenu label="Filters" icon={<FilterIcon />} count={filters} active={constrained}>{chips}{ages}{filterFields}</IconMenu>
    <IconMenu label="Grouping" icon={<LayersIcon />} active={!!group}>{grouping}</IconMenu>
    <IconMenu label="Sort" icon={<SortIcon />}>{sortEditor}</IconMenu>
    <button type="button" className="icon-button" aria-label="Save search" title="Save this search" onClick={save}><BookmarkIcon /></button>{detailsButton}{barToggle}</div></div>;
  const albums = [...new Set(ITEMS.map(item => item.album))], place = openedAlbum ? albums.indexOf(openedAlbum) : -1;
  const step = (to: number) => albums[to] === undefined ? undefined : { title: albums[to], go: () => setOpenedAlbum(albums[to]) };
  const pageMenu = (): MenuEntries => [
    { label: "View", icon: GridIcon, entries: VIEWS.map(({ id, label }) => ({ label, checked: id === view, run: () => setView(id) })) },
    { label: "Select everything shown", icon: CheckCircleIcon, hint: "Ctrl+A", run: () => setSelected(new Set(drawn.map(item => item.id))) }, constrained && { label: "Clear filters", icon: CloseIcon, run: clearAll }];
  const move = (delta: number) => { const next = drawn[drawn.findIndex(item => item.id === active) + delta]; if (next) setActive(next.id); };
  return {
    phrase, setPhrase, entries, drawn, items, view, size, sorting, sortBy, selected, setSelected, active, setActive, inspectorOpen, setInspectorOpen, toolbarCollapsed, setToolbarCollapsed, summary, constrained, clearAll, refreshing,
    copy, hide, onExport, setViewing, onStatus, openAlbum: group === "album" || view === "tree" ? setOpenedAlbum : undefined, setClosed, toolbar, topTools, aside, pageMenu,
    scrollKey: JSON.stringify([phrase, kind, owner, days, damaged, openedAlbum]),
    opened: openedAlbum ? { title: openedAlbum, path: [{ label: "Library", go: () => setOpenedAlbum(null) }], onBack: () => setOpenedAlbum(null), previous: step(place - 1), next: step(place + 1) } : undefined,
    shortcuts: { "In the list": [["j / k or arrows", "Next or previous item"], ["Home / End", "First or last item"], ["Enter or Space", "Open the item"], ["x", "Select or deselect the item"], ["Shift+click", "Select up to here"], ["Ctrl+A", "Select everything shown"], ["Esc", "Clear the selection"]] } as const,
    inspector: <Inspector item={current} onPick={setActive} {...{ move, copy, hide, setViewing, refreshing }} first={drawn[0]?.id === active} last={drawn.at(-1)?.id === active} onClose={() => setInspectorOpen(false)} />,
    dialog: viewing && <Modal className="media-viewer" aria-labelledby="viewer-title" onDismiss={() => setViewing(null)}><div className="viewer-body"><header><h2 id="viewer-title">{viewing.name}</h2><div className="viewer-window-actions"><button type="button" className="icon-button" aria-label="Close" title="Close (Esc)" onClick={() => setViewing(null)}><CloseIcon /></button></div></header>
      <div className="viewer-picture"><Picture item={viewing} /></div></div></Modal>,
  };
}

function Tabs({ value, onChange, counts }: { value: string; onChange: (value: "all" | Kind) => void; counts: Record<string, number> }) {
  return <div className="tablist section-tabs" role="tablist" aria-label="Type">{TABS.map(({ id, label, icon: Icon }, i) => <button type="button" role="tab" key={id} id={"tab-" + id} aria-selected={id === value} aria-controls="library-list" tabIndex={id === value ? 0 : -1} onClick={() => onChange(id)}
    onKeyDown={e => { const to = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: TABS.length - 1 }[e.key]; if (to === undefined || ignoreKey(e.nativeEvent)) return; e.preventDefault(); const next = TABS[(to + TABS.length) % TABS.length]; onChange(next.id); document.getElementById("tab-" + next.id)?.focus(); }}>
    <Icon size={18} />{label}<span className="tab-count item-count" title={counts[id].toLocaleString()}>{shortCount(counts[id])}</span></button>)}</div>;
}

type Props = ReturnType<typeof useLibrary>;
export function Library({ entries, drawn, items, view, size, sorting, sortBy, selected, setSelected, active, setActive, inspectorOpen, setInspectorOpen, summary, constrained, clearAll, copy, hide, onExport, setViewing, onStatus, openAlbum, setClosed, refreshing }: Props) {
  const root = useRef<HTMLDivElement>(null), from = useRef<string | null>(null), focusNext = useRef(false);
  const singleKeys = useSingleKeyShortcuts(), more = useId();
  const folds = entries.filter(isHeading).map(({ heading }) => heading);
  const pinned = entries.findIndex(entry => !isHeading(entry) && entry.id === active);
  const tabStop = pinned < 0 ? drawn[0]?.id : active;
  const mark = !selected.size ? "none" : drawn.every(item => selected.has(item.id)) ? "all" : "some";
  useEffect(() => {
    if (!focusNext.current) return;
    focusNext.current = false;
    const row = root.current?.querySelector<HTMLElement>(`[data-row-key="${active}"]`);
    row?.focus({ preventScroll: true }); row?.scrollIntoView({ block: "nearest" });
  }, [active]);
  const flip = (which: readonly string[], on: boolean) => { const next = new Set(selected); for (const id of which) if (on) next.add(id); else next.delete(id); setSelected(next); };
  /** A plain click shows the item. Shift selects a range, and Ctrl adds or takes away one. */
  function click(event: MouseEvent, item: Item) {
    if (event.shiftKey && from.current) { const [a, b] = [from.current, item.id].map(id => drawn.findIndex(other => other.id === id)).sort((a, b) => a - b); flip(drawn.slice(a, b + 1).map(other => other.id), true); }
    else if (event.ctrlKey || event.metaKey) { flip([item.id], !selected.has(item.id)); from.current = item.id; }
    else { setActive(item.id); from.current = item.id; setInspectorOpen(true); }
  }
  function keydown(event: KeyboardEvent, item: Item) {
    if (event.target !== event.currentTarget || ignoreKey(event.nativeEvent, true)) return;
    const index = drawn.indexOf(item), columns = view === "details" || view === "tree" ? 1 : getComputedStyle(root.current!.querySelector(".items-grid, .items-gallery")!).gridTemplateColumns.split(" ").length;
    const plain = !event.ctrlKey && !event.altKey && !event.shiftKey, letters = plain && singleKeys;
    const to = !plain ? undefined : ({ ArrowDown: index + columns, ArrowUp: index - columns, ArrowRight: columns > 1 ? index + 1 : undefined, ArrowLeft: columns > 1 ? index - 1 : undefined, Home: 0, End: drawn.length - 1 } as Record<string, number | undefined>)[event.key]
      ?? (letters && event.key === "j" ? index + 1 : letters && event.key === "k" ? index - 1 : undefined);
    if (to !== undefined) { const next = drawn[Math.max(0, Math.min(drawn.length - 1, to))]; if (next.id !== active) { focusNext.current = true; setActive(next.id); } }
    else if (plain && (event.key === "Enter" || event.key === " ")) setViewing(item);
    else if (letters && event.key === "x") flip([item.id], !selected.has(item.id));
    else if (event.ctrlKey && event.key.toLowerCase() === "a") setSelected(new Set(drawn.map(other => other.id)));
    else if (event.key === "Escape" && selected.size) setSelected(new Set());
    else return;
    event.preventDefault();
  }
  const menu = (event: MouseEvent, item: Item) => openMenu(event, [{ label: "Open", icon: ExternalIcon, hint: "Enter", run: () => setViewing(item) }, { label: "Copy to this device", icon: DownloadIcon, run: () => copy(1) }, { label: "Details", icon: InfoIcon, run: () => { setActive(item.id); setInspectorOpen(true); } }, "separator",
    { label: selected.has(item.id) ? "Deselect" : "Select", icon: CheckCircleIcon, hint: "x", run: () => flip([item.id], !selected.has(item.id)) }, { label: "Copy name", run: () => copyText(item.name) }, "separator", { label: "Hide", icon: CloseIcon, run: () => hide([item.id]) }], item.name);
  const attrs = (item: Item) => ({ "data-result": item.id, "data-row-key": item.id, "data-inspected": inspectorOpen && active === item.id, "data-selected": selected.has(item.id) || undefined, tabIndex: tabStop === item.id ? 0 : -1,
    onClick: (event: MouseEvent<HTMLElement>) => { if (event.target instanceof Element && !event.target.closest("button, input, label, a")) { event.currentTarget.focus(); click(event, item); } },
    onDoubleClick: (event: MouseEvent) => { if (event.target instanceof Element && !event.target.closest("button:not(.item-title), input, label")) setViewing(item); },
    // Shift would mark the text between two rows.
    onMouseDown: (event: MouseEvent) => { if (event.shiftKey) event.preventDefault(); },
    onContextMenu: (event: MouseEvent) => menu(event, item), onKeyDown: (event: KeyboardEvent) => keydown(event, item) });
  function renderHeading({ heading, items, closed }: Heading) {
    const ids = items.map(item => item.id), on = ids.filter(id => selected.has(id)).length;
    const title = <div className="group-heading"><MarkBox mark={!on ? "none" : on === ids.length ? "all" : "some"} label={`Select group ${heading}`} title={`Select ${plural(ids.length, "item")}`} onChange={on => flip(ids, on)} />
      <button type="button" className="group-toggle" aria-expanded={!closed} aria-label={`${closed ? "Open" : "Close"} group ${heading}`} onClick={() => setClosed(old => { const next = new Set(old); if (!next.delete(heading)) next.add(heading); return next; })}>
        {closed ? <ChevronRightIcon size={16} /> : <ChevronDownIcon size={16} />}<span className="group-label">{heading}</span></button>
      <span className="item-count">{plural(items.length, "item")}<span className="group-size"> · {sum(items)}</span></span>
      {openAlbum && <button type="button" className="icon-button" aria-label={`Open ${heading} on a page of its own`} title="Open on a page of its own" onClick={() => openAlbum(heading)}><FolderIcon size={16} /></button>}</div>;
    return view === "details" ? <tr key={"group/" + heading} className="group-row-heading"><th colSpan={2} scope="rowgroup">{title}</th>{COLUMNS.slice(2).map(column => <td key={column.id} className={"col-" + column.id} />)}</tr>
      : <div key={"group/" + heading} role="heading" aria-level={2} className="result-group-heading">{title}</div>;
  }
  function renderItem(item: Item) {
    const { id, name } = item;
    const check = <input type="checkbox" aria-label={`Select ${name}`} checked={selected.has(id)} onChange={() => { flip([id], !selected.has(id)); from.current = id; }} />;
    const title = <button type="button" className="item-title" tabIndex={-1} title={name} onClick={event => click(event, item)}>{name}</button>;
    // Only a problem is worth a badge. Nearly every item is fine.
    const problem = item.problem && <span className="badge badge-warning"><AlertIcon size={14} />{item.problem}</span>;
    const actions = <div className="card-actions"><button type="button" aria-label={`Copy ${name} to this device`} title="Copy to this device" onClick={() => copy(1)}><DownloadIcon size={16} /><span className="visually-hidden">Copy</span></button>
      <button type="button" aria-label={`More actions for ${name}`} title="More actions" aria-haspopup="menu" onClick={openMenuBelow}><MoreIcon size={16} /><span className="visually-hidden">More</span></button></div>;
    if (view === "details") return <tr key={id} {...attrs(item)}><td className="col-select">{check}</td><th scope="row"><span className="cell-name"><span className="type-icon">{item.kind === "images" ? <ImageIcon size={18} /> : item.kind === "videos" ? <VideoIcon size={18} /> : <FileTextIcon size={18} />}</span>{title}</span></th>
      <td className="col-type">{typeOf(item)}</td><td className="col-size">{formatBytes(item.bytes)}</td><td className="col-date" title={formatTime(item.at)}>{relativeAge(item.at)}</td><td className="col-owner">{item.owner}</td><td className="col-status"><span className="cell-status">{problem}</span></td><td className="col-actions">{actions}</td></tr>;
    return <article key={id} {...attrs(item)} className="result-card"><div className="card-media"><Picture item={item} /><label className="card-check" title="Select">{check}</label>{actions}</div>
      <div className="card-body"><strong className="card-title">{title}</strong><span className="card-origin">{item.owner}</span><div className="card-facts"><span title={formatTime(item.at)}>{relativeAge(item.at)}</span><span>{typeOf(item)}</span><span>{formatBytes(item.bytes)}</span></div>
        <div className="card-evidence">{problem}</div></div></article>;
  }
  const treeRow = (entry: Entry) => {
    if (isHeading(entry)) return <div key={keyOf(entry)} className="tree-line" data-branch="" role="treeitem" aria-level={1} aria-expanded={!entry.closed}><button type="button" className="tree-toggle" onClick={() => setClosed(old => { const next = new Set(old); if (!next.delete(entry.heading)) next.add(entry.heading); return next; })}>
      {entry.closed ? <ChevronRightIcon size={16} /> : <ChevronDownIcon size={16} />}<span>{entry.heading}</span><span className="item-count">{entry.items.length}</span></button><span className="item-size">{sum(entry.items)}</span><span className="item-date">{relativeAge(entry.items[0].at)}</span></div>;
    return <div key={entry.id} {...attrs(entry)} className="tree-line" role="treeitem" aria-level={2} aria-selected={selected.has(entry.id)} style={{ "--level": 1 } as CSSProperties}><input type="checkbox" aria-label={`Select ${entry.name}`} checked={selected.has(entry.id)} onChange={() => flip([entry.id], !selected.has(entry.id))} />
      <button type="button" className="tree-toggle" tabIndex={-1} onClick={event => click(event, entry)}><span>{entry.name}</span></button><span className="item-size">{formatBytes(entry.bytes)}</span><span className="item-date">{relativeAge(entry.at)}</span></div>;
  };
  const list = { items: entries, itemKey: keyOf, isWide: isHeading, pinned, render: (entry: Entry) => isHeading(entry) ? renderHeading(entry) : renderItem(entry) };
  if (!items.length) return <div className="browse-state"><h2>No matching results</h2><p>Try a different search or remove a filter.</p>{constrained && <button type="button" className="primary-btn" onClick={clearAll}>Clear filters</button>}</div>;
  return <div className="browse-results" id="library-list" ref={root} aria-busy={refreshing}>
    <div className="result-count">{view !== "details" && view !== "tree" && <MarkBox mark={mark} label="Select everything shown" onChange={on => setSelected(new Set(on ? drawn.map(item => item.id) : []))} />}
      <span><strong>{items.length.toLocaleString()}</strong> {items.length === 1 ? "item" : "items"} · {sum(items)}</span><span className="visually-hidden">{summary}</span>
      {folds.length > 0 && <span className="group-folds"><button type="button" className="link-button" onClick={() => setClosed(new Set(view === "tree" ? [] : folds))}>Close all groups</button><button type="button" className="link-button" onClick={() => setClosed(new Set(view === "tree" ? folds : []))}>Open all</button></span>}</div>
    {view === "tree" ? <div className="tree-browser"><div role="tree" aria-label="Items by album" aria-multiselectable="true"><LongList {...list} kind="tree" isWide={undefined} render={treeRow} /></div></div>
      : view === "details" ? <div className="table-scroll panel"><table className="data-table results-table" aria-label="Library" aria-rowcount={entries.length + 1}><colgroup>{COLUMNS.map(column => <col key={column.id} className={"col-" + column.id} />)}</colgroup>
        <thead><tr>{COLUMNS.map(column => { const now = "sort" in column && sorting[0].field === column.sort ? sorting[0].direction : null;
          return <th scope="col" key={column.id} className={"col-" + column.id} aria-sort={now ? now === "asc" ? "ascending" : "descending" : undefined}>{column.id === "select" ? <MarkBox mark={mark} label="Select everything shown" onChange={on => setSelected(new Set(on ? drawn.map(item => item.id) : []))} />
            : "sort" in column ? <button type="button" className="sort-head" title={`Sort by ${column.label.toLowerCase()}`} onClick={() => sortBy({ field: column.sort, direction: now === "asc" ? "desc" : now ? "asc" : column.sort === "at" || column.sort === "bytes" ? "desc" : "asc" })}>{column.label}{now === "asc" ? <ChevronUpIcon size={14} /> : now ? <ChevronDownIcon size={14} /> : null}</button> : <span className={column.id === "actions" ? "visually-hidden" : undefined}>{column.label}</span>}</th>; })}</tr></thead>
        <LongList {...list} kind="details" table /></table></div>
      : <LongList {...list} kind={view} className={"items-" + view} style={{ "--thumbnail-size": size + "px" } as CSSProperties} />}
    {selected.size > 0 && <section aria-label="Selection" className="bulk-bar"><button type="button" className="icon-button" aria-label="Deselect all" title="Deselect all (Esc)" onClick={() => setSelected(new Set())}><CloseIcon size={16} /></button>
      <strong className="bulk-count">{selected.size.toLocaleString()} selected</strong><button type="button" className="primary-btn" onClick={() => copy(selected.size)}><DownloadIcon size={16} />Copy to this device</button><button type="button" onClick={() => hide([...selected])}>Hide</button>
      <button type="button" className="icon-button" popoverTarget={more} aria-label="More actions" title="More actions"><MoreIcon size={18} /></button>
      <div popover="auto" id={more} className="panel browse-popover menu-popover" aria-label="More actions"><button type="button" popoverTarget={more} popoverTargetAction="hide" onClick={onExport}>Export the list</button><button type="button" className="menu-danger" popoverTarget={more} popoverTargetAction="hide" onClick={() => onStatus("This would ask first, and then delete.")}>Delete from this device…</button></div></section>}
  </div>;
}

function Inspector({ item, move, onPick, first, last, copy, hide, setViewing, onClose }: { item: Item | null; move: (delta: number) => void; onPick: (id: string) => void; first: boolean; last: boolean; copy: (count: number) => void; hide: (ids: readonly string[]) => void; setViewing: (item: Item) => void; onClose: () => void }) {
  const [tab, setTab] = useState<"Details" | "Album">("Details"), [height, setHeight] = useStored(`${STORAGE_PREFIX}.previewHeight`, parseSize), menu = useId();
  const pane = useRef<HTMLElement>(null);
  useEffect(() => { pane.current?.focus({ preventScroll: true }); }, []);
  const album = item ? ITEMS.filter(other => other.album === item.album && Math.floor((Number(other.id) - 1) / 9) === Math.floor((Number(item.id) - 1) / 9)) : [];
  return <aside ref={pane} className="inspector-drawer" aria-label="Details" tabIndex={-1} onKeyDown={e => {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    if (!step || ignoreKey(e.nativeEvent, true) || (e.target instanceof Element && e.target.closest("[role='tablist'], [role='separator'], input"))) return;
    e.preventDefault(); move(step);
  }}><header className="drawer-header"><span className="drawer-icon"><InfoIcon /></span><h2>{item?.name ?? "Nothing is open"}</h2><button type="button" className="icon-button" aria-label="Close details" title="Close (i)" onClick={onClose}><CloseIcon /></button></header>
    {!item ? <p className="muted">Click an item to see it here.</p> : <>
      <div className="pane-preview" data-sized={height !== null || undefined} style={height === null ? undefined : { "--preview-height": height + "px" } as CSSProperties}><div className="preview-stage" data-preview=""><button type="button" className="stage-open" data-medium={item.kind} aria-label={`Open ${item.name}`} onClick={() => setViewing(item)}><Picture item={item} inPane /></button>
        {album.length > 1 && <span className="slide-position" role="status">{album.indexOf(item) + 1} of {album.length}</span>}
        <button type="button" className="slide-prev" aria-label="Previous item" title="Previous (←)" aria-disabled={first} {...off(first && "This is the first item")} onClick={() => move(-1)}><ChevronLeftIcon /></button>
        <button type="button" className="slide-next" aria-label="Next item" title="Next (→)" aria-disabled={last} {...off(last && "This is the last item")} onClick={() => move(1)}><ChevronRightIcon /></button></div>
        <ResizeHandle label="Height of the preview" orientation="horizontal" measure={handle => handle.previousElementSibling!.getBoundingClientRect().height} limits={() => [120, Math.max(120, window.innerHeight - 200)]} onResize={setHeight} /></div>
      <div className="preview-strip" style={{ gridTemplateColumns: `repeat(${Math.min(6, album.length)}, minmax(0, 1fr))` }} role="group" aria-label="More of this album">{album.slice(0, 6).map(other => <button type="button" key={other.id} aria-label={other.name} title={other.name} aria-pressed={other === item} onClick={() => onPick(other.id)}><Picture item={other} /></button>)}</div>
      <p className="stage-caption"><button type="button" className="link-button" title="Open in the viewer" onClick={() => setViewing(item)}>{item.name}</button><span className="muted">{typeOf(item)}</span></p>
      <div className="inspector-actions"><div className="split-button"><span className="confirm-inline"><button type="button" onClick={() => copy(1)}><DownloadIcon size={16} />Copy · {formatBytes(item.bytes)}</button></span><button type="button" className="split-toggle" popoverTarget={menu} aria-label="More ways to copy" title="More ways to copy"><ChevronDownIcon size={16} /></button>
        <div id={menu} popover="auto" className="panel browse-popover menu-popover" aria-label="More ways to copy"><button type="button" popoverTarget={menu} popoverTargetAction="hide" onClick={() => copy(album.length)}>Copy the whole album</button></div></div><button type="button" onClick={() => hide([item.id])}>Hide</button></div>
      <SectionTabs label="About the item" tabs={["Details", "Album"] as const} value={tab} change={setTab} labels={{ Album: `Album (${album.length})` }}>{tab === "Details" ? <><dl className="fact-list">
        <div><dt><UserIcon size={18} />Person</dt><dd>{item.owner}</dd></div><div><dt><CalendarIcon size={18} />Added</dt><dd>{relativeAge(item.at)} <span className="muted">({formatTime(item.at)})</span></dd></div><div><dt><DatabaseIcon size={18} />Size</dt><dd>{formatBytes(item.bytes)}</dd></div><div><dt><LayersIcon size={18} />Album</dt><dd>{item.album}</dd></div></dl>
        <div className="check-cards"><div className="check-card" data-ok={!item.problem}><ShieldIcon /><div><strong>{item.problem ? "Some of it can’t be read" : "Everything can be read"}</strong><span>{item.problem ? "Copy it again from its source." : "Checked when it was added."}</span></div>{item.problem ? <AlertIcon /> : <CheckCircleIcon />}</div></div></>
        : <ol className="member-list">{album.map(other => <li key={other.id}><button type="button" onClick={() => setViewing(other)}>{other.name}</button> <span className="muted">{formatBytes(other.bytes)}</span></li>)}</ol>}</SectionTabs></>}
  </aside>;
}
