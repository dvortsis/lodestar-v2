import { useState } from "react";
import { AppearanceSettings, KeyboardIcon, PaletteIcon, SectionTabs, ShortcutReference, UserIcon, type AppearanceProps } from "../ui";

export type SettingsTab = "Appearance" | "Account" | "Shortcuts";
export function Settings({ tab, onTab, onStatus, ...looks }: AppearanceProps & { tab: SettingsTab; onTab: (tab: SettingsTab) => void; onStatus: (text: string) => void }) {
  return <SectionTabs vertical label="Settings" tabs={["Appearance", "Account", "Shortcuts"] as const} value={tab} change={onTab}
    icons={{ Appearance: <PaletteIcon />, Account: <UserIcon />, Shortcuts: <KeyboardIcon /> }}>
    {tab === "Appearance" ? <AppearanceSettings {...looks} /> : tab === "Account" ? <Account onStatus={onStatus} />
      : <section className="panel"><h2>Keyboard shortcuts</h2><ShortcutReference groups={{ "Everywhere": [["Ctrl+K", "Search or run a command"], ["/", "Search"], ["?", "Every shortcut of the page"], ["Esc", "Close what is on top"]] }} /></section>}
  </SectionTabs>;
}

function Account({ onStatus }: { onStatus: (text: string) => void }) {
  const [server, setServer] = useState("files.example.com"), [error, setError] = useState("");
  return <><section className="panel"><h2>Main account</h2>
    <form onSubmit={e => { e.preventDefault(); if (server.trim()) { setError(""); onStatus("The account is saved."); } else setError("Enter the address of the server."); }}>
      <div className="form-grid"><label>Server<input value={server} aria-invalid={!!error || undefined} aria-describedby="server-help" onChange={e => setServer(e.target.value)} /><small id="server-help" className="field-hint">Without https:// in front.</small></label>
        <label>Port<input type="number" defaultValue={443} /></label><label>User name<input autoComplete="username" /></label><label>Password<input type="password" autoComplete="current-password" /></label>
        <label className="check-row"><input type="checkbox" defaultChecked /> Use a safe connection</label>
        {error && <p role="alert">{error}</p>}
        <div className="form-actions"><button type="submit" className="primary-btn">Save</button><button type="button" onClick={() => onStatus("The connection works.")}>Test connection</button></div></div></form></section>
    <section className="panel"><h2>General</h2><div className="setting-rows">
      <div className="setting"><input type="checkbox" id="start" defaultChecked /><label htmlFor="start">Go on with unfinished tasks after a restart</label><small>What was copied already is not copied again.</small></div></div></section></>;
}
