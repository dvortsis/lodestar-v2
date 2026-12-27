import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertIcon, AppShell, BookmarkIcon, ControlsIcon, DatabaseIcon, formatBytes, GridIcon, HomeIcon, ImageIcon, LayersIcon, plural, QueueIcon, SettingsIcon, shortCount,
  steadyNumber, tip, Tray, TrayRow, useAppearance, useSpeed, useUndoNotice, VideoIcon, FileTextIcon, type Brand, type RuleWork, type Section } from "../ui";
import logoDark from "./brand/logo-dark.svg";
import logoLight from "./brand/logo-light.svg";
import markDark from "./brand/mark-dark.svg";
import markLight from "./brand/mark-light.svg";
import retroDark from "./brand/retro-dark.svg";
import retroLight from "./brand/retro-light.svg";
import { ITEMS, SOURCES, TASKS, type Source, type Task } from "./data";
import { Home } from "./Home";
import { Library, useLibrary } from "./Library";
import { Parts } from "./Parts";
import { Rules, RULES, type Rule } from "./Rules";
import { Saved } from "./Saved";
import { Settings, type SettingsTab } from "./Settings";
import { Sources } from "./Sources";
import { Tasks } from "./Tasks";

const BRAND: Brand = {
  name: "Your App",
  logos: {
    dark: { default: { src: logoDark, width: 226, height: 66 }, retro: { src: retroDark, width: 236, height: 66 } },
    light: { default: { src: logoLight, width: 226, height: 66 }, retro: { src: retroLight, width: 236, height: 66 } },
  },
  mark: { dark: markDark, light: markLight },
  tagline: ["Your line goes here.", "And a quieter one."],
};
export type PageId = "home" | "library" | "sources" | "saved" | "rules" | "tasks" | "parts" | "settings";
const PAGES = ["home", "library", "sources", "saved", "rules", "tasks", "parts", "settings"] as const;

/** The page is in the address, so that Back, a reload and a link work. */
function usePage() {
  const read = () => PAGES.find(page => page === location.hash.slice(1)) ?? "home";
  const [page, setPage] = useState<PageId>(read);
  useEffect(() => {
    const change = () => setPage(read());
    window.addEventListener("hashchange", change);
    return () => window.removeEventListener("hashchange", change);
  }, []);
  return [page, useCallback((id: PageId) => { location.hash = id; }, [])] as const;
}

export function App() {
  const looks = useAppearance();
  const [page, go] = usePage();
  const [status, setStatus] = useState("");
  const [offline, setOffline] = useState(false);
  const [paused, setPaused] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("Appearance");
  const [recent, setRecent] = useState<readonly string[]>([]);
  const [refreshing, setRefreshing] = useState(false);
  const [exporting, setExporting] = useState<number | null>(null);
  const [sources, setSources] = useState<readonly Source[]>(SOURCES);
  const [tasks, setTasks] = useState<readonly Task[]>(TASKS);
  const [rules, setRules] = useState<readonly Rule[]>(RULES);
  const ruleDesk = useRef<RuleWork | null>(null);
  const { onUndoNotice, toast } = useUndoNotice();
  const library = useLibrary({ onStatus: setStatus, onUndoNotice, onExport: () => setExporting(0), refreshing });

  // Stands for a server that reports its progress about once a second.
  useEffect(() => {
    if (paused || offline) return;
    let beat = 0;
    const timer = window.setInterval(() => {
      const wave = 1 + Math.sin(++beat / 6) / 4;
      setSources(all => all.map(source => source.state !== "syncing" ? source : { ...source, done: Math.min(source.total, source.done + Math.round(310 * wave)),
        step: [Math.min(source.step![1], source.step![0] + Math.round(310 * wave)), source.step![1]], fresh: source.fresh! + beat % 3 }));
      setTasks(all => all.map(task => task.state !== "running" ? task : { ...task, done: Math.min(task.bytes, task.done + 6.2e6 * wave) }));
      setExporting(done => done === null ? null : done >= 100 ? null : done + 4);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [paused, offline]);

  const syncing = sources.filter(source => source.state === "syncing"), working = syncing.length > 0 && !paused && !offline;
  const [done, total] = syncing.reduce(([a, b], { step }) => [a + step![0], b + step![1]], [0, 0]);
  const speed = useSpeed(working ? done : null);
  const running = tasks.find(task => task.state === "running");
  const taskSpeed = useSpeed(running && !paused && !offline ? running.done : null);
  const open = tasks.filter(task => task.state === "running" || task.state === "queued").length;
  const failed = tasks.filter(task => task.state === "failed").length;
  const sections: readonly Section<PageId>[] = useMemo(() => [
    { id: "home", label: "Home", subtitle: "What is new, what is running and what needs you.", icon: HomeIcon, group: 0, shortcut: true },
    { id: "library", label: "Library", subtitle: "Everything from your sources, as pictures or as a list.", icon: GridIcon, group: 0, shortcut: true, count: ITEMS.length, countTip: plural(ITEMS.length, "item") },
    { id: "sources", label: "Sources", subtitle: "Where your items come from, and how far each source is read.", icon: DatabaseIcon, group: 0, shortcut: true },
    { id: "saved", label: "Saved views", subtitle: "Searches that you keep, and how lists look while they load.", icon: BookmarkIcon, group: 0, shortcut: true },
    { id: "rules", label: "Rules", subtitle: "What happens by itself, put together from parts.", icon: ControlsIcon, group: 1, shortcut: true },
    { id: "tasks", label: "Tasks", subtitle: "What is running, what comes next and what has finished.", icon: QueueIcon, group: 1, shortcut: true, count: open, attention: true, countTip: `${plural(open, "task")} running or waiting` },
    { id: "parts", label: "Parts", subtitle: "Every small part of the kit once.", icon: LayersIcon, group: 2, shortcut: true },
    { id: "settings", label: "Settings", subtitle: "Appearance, account and shortcuts.", icon: SettingsIcon, group: 2, shortcut: true },
  ], [open]);
  const counts = { images: ITEMS.filter(item => item.kind === "images").length, videos: ITEMS.filter(item => item.kind === "videos").length, documents: ITEMS.filter(item => item.kind === "documents").length };
  const rate = speed.now === null ? "Measuring speed" : `${steadyNumber(speed.now)} items/s`;
  const inLibrary = page === "library";
  const openSettings = (tab: SettingsTab) => { setSettingsTab(tab); go("settings"); };

  return <AppShell {...looks} brand={BRAND} sections={sections} section={page} onSectionChange={go} onAppearance={() => openSettings("Appearance")}
    account={{ label: "Your account", detail: "Signed in as you", onSignOut: () => setStatus("This sample has no sign-in.") }}
    search={{ placeholder: "Search items and people", value: library.phrase, recent, onSearch: text => {
      if (text) setRecent(old => [text, ...old.filter(other => other !== text)].slice(0, 5));
      library.setPhrase(text); if (!inLibrary) go("library");
    } }}
    widgets={[
      { id: "accounts", label: "Accounts", detail: offline ? "Offline" : "2 of 2 connected", state: offline ? "attention" : "ok", onClick: () => openSettings("Account"),
        title: tip("Your accounts", ["Main account", offline ? "Offline" : "Ready"], ["Backup account", offline ? "Offline" : "Ready"], "Click for the account settings") },
      { id: "sync", label: "Sync", progress: true, percent: total ? Math.floor(done / total * 100) : null, amount: total ? [done, total] : undefined, speed, onClick: () => go("sources"),
        state: working ? "busy" : "idle", detail: working ? rate : paused ? "Paused" : offline ? "Offline" : "Up to date",
        title: tip(`Reading ${plural(syncing.length, "source")}`, ["Items read", done], ["Items to read", total], working && speed.now !== null && ["Speed now", rate], "Click to open Sources") },
    ]}
    switches={[{ label: "Offline mode", on: offline, onChange: on => { setOffline(on); setStatus(on ? "Offline mode is on." : "Connected again."); } },
      { label: "Pause all", on: paused, onChange: on => { setPaused(on); setStatus(on ? "All work is paused." : "Work goes on."); } }]}
    footer={<>
      <span className="footer-item footer-source" title="Main account and backup account"><span className={"connection-dot" + (offline ? "" : " ok")} aria-hidden="true" /><span className="footer-text">{offline ? "Offline" : "Main account · 2 of 2 connected"}</span></span>
      <a className="footer-item" href="#tasks" title={tip("Tasks", ["Running or waiting", open], failed > 0 && ["Failed", failed], "Click to open Tasks")}>
        {running && !paused && !offline ? <span className="busy-bars" aria-hidden="true"><i /><i /><i /></span> : <QueueIcon size={16} />}
        <span className="footer-text">{[`${open} open`, taskSpeed.now !== null && `${formatBytes(taskSpeed.now)}/s`].filter(Boolean).join(" · ")}</span></a>
      <span className="footer-item live-counts"><span className="live-counts-label">Library</span>
        {([["images", ImageIcon, "Images"], ["videos", VideoIcon, "Videos"], ["documents", FileTextIcon, "Documents"]] as const).map(([kind, Icon, label]) =>
          <span className="live-count" key={kind} title={tip([label, counts[kind]])}><Icon size={16} /><span className="visually-hidden">{label} </span>{shortCount(counts[kind])}</span>)}</span>
    </>}
    status={status} resultStatus={inLibrary ? library.summary : undefined}
    shortcuts={inLibrary ? library.shortcuts : undefined} pageMenu={inLibrary ? library.pageMenu : undefined}
    refresh={page === "settings" ? undefined : { busy: refreshing, run: () => { setRefreshing(true); window.setTimeout(() => { setRefreshing(false); setStatus("The page is up to date."); }, 900); } }}
    opened={inLibrary ? library.opened : undefined}
    toolbar={inLibrary ? library.toolbar : undefined} topTools={inLibrary ? library.topTools : undefined} pageAside={inLibrary ? library.aside : undefined}
    toolbarCollapsed={library.toolbarCollapsed} onToolbarCollapsedChange={library.setToolbarCollapsed} scrollKey={inLibrary ? library.scrollKey : undefined}
    inspector={inLibrary ? library.inspector : undefined} inspectorOpen={library.inspectorOpen} onInspectorChange={library.setInspectorOpen}
    notice={offline && page !== "settings" ? <div className="connection-notice" role="status"><AlertIcon /><p><strong>Offline mode is on.</strong> Nothing is read from your accounts. What is here already still opens.</p>
      <button type="button" onClick={() => setOffline(false)}>Go online</button></div> : undefined}
    tray={exporting === null ? undefined : <Tray><TrayRow label="Export" phase="running" title="Exporting the list" done={exporting} total={100}
      note={`${exporting} of 100 items`} actions={<button type="button" onClick={() => { setExporting(null); setStatus("The export was stopped."); }}>Cancel</button>} /></Tray>}
    overlays={<>{toast}{library.dialog}</>}>
    {page === "home" ? <Home go={go} {...{ sources, tasks, speed, working, rate }} />
      : page === "library" ? <Library {...library} />
      : page === "sources" ? <Sources {...{ sources, setSources, onUndoNotice }} onStatus={setStatus} onBrowse={() => go("library")} />
      : page === "saved" ? <Saved onStatus={setStatus} onUndoNotice={onUndoNotice} onOpen={text => { library.setPhrase(text); go("library"); }} />
      : page === "rules" ? <Rules {...{ rules, setRules, onUndoNotice }} desk={ruleDesk} onStatus={setStatus} onReturn={() => go("rules")} />
      : page === "tasks" ? <Tasks {...{ tasks, setTasks, paused, onUndoNotice }} speed={taskSpeed} setPaused={setPaused} onStatus={setStatus} />
      : page === "parts" ? <Parts onStatus={setStatus} />
      : <Settings {...looks} tab={settingsTab} onTab={setSettingsTab} onStatus={setStatus} />}
  </AppShell>;
}
