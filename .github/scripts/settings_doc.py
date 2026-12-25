#!/usr/bin/env python3
"""Holds the guide's settings reference to the settings Lodestar has.

`docs/user/appendix-b-settings-reference.md` describes the settings a person
may want to decide on. For each row that names a setting, this compares the
label, the variable, the `config.toml` key, the default, the range and
"Applies after restart" with what the server says of itself in two golden
files that `cargo test -p lodestar` keeps current:

- `settings_index.txt`: every section's fields and schema;
- `setting_defaults.txt`: every default.

Every other setting is on LEFT_OUT with a reason, so a new one can't be
forgotten: give it a row, or a line there.

Stdlib only. Run it from the repository's root:
    python3 -I .github/scripts/settings_doc.py
"""

import json
import re
import sys
from pathlib import Path

DOC = "docs/user/appendix-b-settings-reference.md"
GOLDEN = "crates/lodestar/src/settings/golden/"
MESSAGES = "web/src/lib/features/**/messages/en.json"

# Settings without a row, by reason. The appendix's first paragraph sends the
# reader to the screens for those a screen has.
LEFT_OUT = {
    "read-only, and the template's Data row covers it": ["general.data_dir"],
    "the Web UI row covers the port; the address stays as it is": ["network.http_bind"],
    "no screen sets it yet": [
        "content.torznab_adult", "content.stremio_adult",
        "transport.utp", "transport.fallback_to_tcp",
        "logging.temporary_verbosity", "logging.temporary_until", "logging.event_log_errors",
    ],
    "a limit or a switch to leave alone; its screen explains it": [
        "network.dht_enabled", "crawler.timeout_secs", "crawler.max_metadata_mib",
        "trackers.dht_scrape", "trackers.interval_secs", "trackers.http_interval_secs",
        "storage.mmap_mib", "storage.archive_raw", "search.heap_mib",
    ],
    "the Download clients row names it": ["integrations.default_client"],
    "another app's address and key; its screen explains them": [
        "integrations.torznab_url", "integrations.torznab_api_key",
    ],
    "a channel's own details; its screen explains them, and section 5.4 sets a channel up": [
        "notifications.ntfy_url", "notifications.ntfy_token", "notifications.ntfy_priority",
        "notifications.ntfy_allow_private", "notifications.discord_url",
        "notifications.email_host", "notifications.email_port", "notifications.email_security",
        "notifications.email_username", "notifications.email_password",
        "notifications.email_from", "notifications.email_to",
        "notifications.email_allow_private", "notifications.webhook_url",
        "notifications.webhook_allow_private", "notifications.webhook_secret",
    ],
    "what Insights records; its screen explains it": [
        "insights.query_logging", "insights.query_retention_days",
    ],
    "a matter of taste": [
        "preferences.theme", "preferences.theme_dark", "preferences.mode",
        "preferences.density", "preferences.motion", "preferences.illustrations",
        "preferences.shortcuts", "preferences.shortcut_keys", "preferences.language",
        "preferences.time_zone", "preferences.first_day_of_week", "preferences.group_versions",
    ],
    "log detail for tracking down a problem; its screen has it": [
        "logging.events", "logging.components", "logging.libraries", "logging.data_until",
        "logging.kinds", "logging.peer_activity_until", "logging.change_details_until",
        "logging.console_format", "logging.console_detail", "logging.console_level",
        "logging.file_folder", "logging.file_level", "logging.file_size_mib",
        "logging.file_count", "logging.file_total_mib",
    ],
}

# Keys of `config.toml` that no screen has, and the variable each has.
FILE_ONLY = {
    "http.allowed_hosts": "LODESTAR_HTTP_ALLOWED_HOSTS",
    "cluster.enabled": None,
    "cluster.listen": None,
}

# Labels that aren't `settings_<section>_<name>_label`, joined by ": ".
LABELS = {
    "updates.mode": ["settings_updates_how_heading"],
    "updates.level": ["settings_updates_level_heading"],
    "updates.security_fixes": ["settings_updates_security_label"],
    "updates.channel": ["settings_updates_adv_channel"],
    "updates.wait_days": ["settings_updates_adv_wait"],
    "updates.window": ["settings_updates_adv_window"],
    "updates.allow_reindex": ["settings_updates_adv_reindex"],
    "updates.notify_before": ["settings_updates_adv_notify", "settings_updates_adv_notify_before"],
    "updates.notify_after": ["settings_updates_adv_notify", "settings_updates_adv_notify_after"],
    "updates.notify_failure": ["settings_updates_adv_notify", "settings_updates_adv_notify_failure"],
    "content.show_adult": ["appearance_adult_label"],
    "content.export_adult": ["settings_outputs_adult_label"],
    "logging.data": ["settings_logging_preset"],
    "logging.file_enabled": ["settings_logoutput_file_enabled_label"],
    "logging.file_max_age_days": ["settings_logoutput_file_max_age_days_label"],
}

# Defaults the page words in its own way: the value the words stand for, and
# the words. A changed default fails here until both are changed.
WORDED = {
    "updates.security_fixes": ("auto", "On under Install automatically, off under Check and notify"),
    "updates.mode": ("off", "Off"),
    "updates.level": ("fixes", "Fixes only"),
    "updates.channel": ("stable", "Stable"),
    "updates.window": ("03:00-05:00", "`03:00-05:00`"),
    "crawler.max_sockets": (0, "Automatic"),
    "crawler.interface": ("", "Empty: any connection"),
    "http.allowed_hosts": ([], "Empty"),
    "watch.folder": ("", "Empty: off"),
    "logging.verbosity": ("normal", "Normal"),
    "logging.data": ("private", "Private"),
    "logging.file_max_age_days": (14, "14 days"),
    "insights.digest_hour": (3, "3 (03:00)"),
}


def registry(text):
    """{key: (field, schema)} from `settings_index.txt`."""
    index = json.loads(text[text.index("{"):])
    out = {}
    for s in index["sections"]:
        for f in s["fields"]:
            out[f"{s['section']}.{f['name']}"] = (f, s["schema"]["properties"][f["name"]])
    return out


def defaults(text):
    """{key: value} from `setting_defaults.txt`."""
    return {k: json.loads(v) for k, v in (line.split(" ", 1) for line in text.splitlines())}


def rows(text):
    """Each table row that names a setting: (line number, key, {column: cell})."""
    out, header, table = [], None, None
    for n, line in enumerate(text.splitlines(), 1):
        if line.startswith("#"):
            table = None
        if not line.startswith("|"):
            header = None
            if m := re.search(r"under `\[(\w+)\]`", line):
                table = m[1]
            continue
        cells = [c.strip() for c in re.split(r"(?<!\\)\|", line.strip())[1:-1]]
        if header is None:
            header = cells
        elif header[0] == "Setting (key)" and not set(line) <= set("|-: "):
            m = re.match(r"`([\w.]+)`", cells[0])
            key = m[1] if m else cells[0]
            if m and "." not in key and table:
                key = f"{table}.{key}"
            out.append((n, key, dict(zip(header, cells))))
    return out


def in_words(key, value, schema, messages):
    """The words the page uses for a default, or None if it needs a WORDED line."""
    if key in WORDED:
        known, words = WORDED[key]
        return words if known == value and type(known) is type(value) else None
    option = messages.get(f"settings_{key.replace('.', '_')}_option_{value}")
    if option:
        return option
    if isinstance(value, bool):
        return "On" if value else "Off"
    if key == "trackers.trackers" and value:
        return "Public trackers"
    if value == []:
        return "None"
    return str(value) if isinstance(value, int) else None


def config_key(cell):
    """The `config.toml` key a first cell names, dotted, or None."""
    if m := re.search(r"`(\w+)` under `\[(\w+)\]`", cell):
        return f"{m[2]}.{m[1]}"
    m = re.search(r"`([\w.]+)` in `config\.toml`", cell)
    return m[1] if m else None


def bounds(cell):
    """The range a cell gives ("0 to 14", "up to 4,096"), or None."""
    if m := re.search(r"\b([\d,]+) to ([\d,]+)\b", cell):
        return int(m[1].replace(",", "")), int(m[2].replace(",", ""))
    m = re.search(r"up to ([\d,]*\d)", cell)
    return (None, int(m[1].replace(",", ""))) if m else None


def check_row(key, cells, reg, values, messages):
    """What is wrong with one row."""
    first, notes = cells["Setting (key)"], cells.get("Notes", "")
    if key in FILE_ONLY:
        want_env, field, schema = FILE_ONLY[key], None, {}
    elif key in reg:
        field, schema = reg[key]
        want_env = field.get("env")
    else:
        return ["no such setting"]
    bad = []
    env = re.search(r"LODESTAR_\w+", first)
    env = env[0] if env else None
    if env != want_env:
        bad.append(f"the variable is {want_env}, the page has {env}")
    named = config_key(first)
    if field and named and named != schema.get("x-config"):
        bad.append(f"the config.toml key is {schema.get('x-config')}, the page has {named}")
    if key not in values:
        bad.append("no default in setting_defaults.txt")
    elif key in FILE_ONLY and key not in WORDED:
        value = values[key]
        want = value if isinstance(value, str) else json.dumps(value)
        if cells["Default"].strip("`") != want:
            bad.append(f"the default is {want}, the page has {cells['Default']}")
    else:
        want = in_words(key, values[key], schema, messages)
        if want is None:
            bad.append(
                f"the default is now {json.dumps(values[key])}: change the row, "
                "and its words under WORDED"
            )
        elif cells["Default"] != want:
            bad.append(f"the default is {want}, the page has {cells['Default']}")
    if not field:
        return bad
    names = LABELS.get(key, [f"settings_{key.replace('.', '_')}_label"])
    label = ": ".join(messages.get(n, f"(no message {n})") for n in names)
    if cells["Label"] != label:
        bad.append(f"the label is {label}, the page has {cells['Label']}")
    if ("after restart" in " ".join(cells.values()).lower()) != field["restart_required"]:
        bad.append(
            'it needs a restart: add "Applies after restart."'
            if field["restart_required"]
            else "it applies at once, the page says after restart"
        )
    given = bounds(notes) if schema.get("type") == "integer" else None
    if given:
        low, high = given
        if high != schema.get("maximum") or low not in (None, schema.get("minimum")):
            bad.append(
                f"the range is {schema.get('minimum')} to {schema.get('maximum')}, "
                f"the page has {'up to' if low is None else f'{low} to'} {high}"
            )
    return bad


def check(doc, index, default_lines, messages):
    """Every difference, one line each."""
    reg, values, problems, seen = registry(index), defaults(default_lines), [], set()
    for n, key, cells in rows(doc):
        if key in seen:
            problems.append(f"{DOC}:{n}: {key}: a second row")
        seen.add(key)
        problems += [f"{DOC}:{n}: {key}: {p}" for p in check_row(key, cells, reg, values, messages)]
    left = [k for keys in LEFT_OUT.values() for k in keys]
    for key in reg:
        if key not in seen and key not in left:
            problems.append(f"{key}: not in {DOC}: give it a row, or a reason under LEFT_OUT")
    problems += [f"{k}: under LEFT_OUT, and has a row" for k in left if k in seen]
    problems += [f"{k}: under LEFT_OUT, and no such setting" for k in left if k not in reg]
    problems += [f"{k}: under LEFT_OUT twice" for k in sorted(set(left)) if left.count(k) > 1]
    problems += [f"{k}: under WORDED or FILE_ONLY, and has no row"
                 for k in sorted({*WORDED, *FILE_ONLY}) if k not in seen]
    return problems


def main(root="."):
    root = Path(root)
    problems = check(
        (root / DOC).read_text(encoding="utf-8"),
        (root / GOLDEN / "settings_index.txt").read_text(encoding="utf-8"),
        (root / GOLDEN / "setting_defaults.txt").read_text(encoding="utf-8"),
        {k: v for f in sorted(root.glob(MESSAGES))
         for k, v in json.loads(f.read_text(encoding="utf-8")).items()},
    )
    for p in problems:
        print(p)
    print(f"settings reference: {len(problems)} differences" if problems else "settings reference: ok")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
