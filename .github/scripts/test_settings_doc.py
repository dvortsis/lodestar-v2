#!/usr/bin/env python3
"""Tests for settings_doc.py: the guide's settings reference is right as it
stands, and each kind of difference is found."""

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import settings_doc as sd  # noqa: E402

ROOT = Path(__file__).parents[2]


def load():
    messages = {}
    for f in ROOT.glob(sd.MESSAGES):
        messages.update(json.loads(f.read_text(encoding="utf-8")))
    return {
        "doc": (ROOT / sd.DOC).read_text(encoding="utf-8"),
        "index": (ROOT / sd.GOLDEN / "settings_index.txt").read_text(encoding="utf-8"),
        "default_lines": (ROOT / sd.GOLDEN / "setting_defaults.txt").read_text(encoding="utf-8"),
        "messages": messages,
    }


class SettingsDoc(unittest.TestCase):
    def setUp(self):
        self.real = load()

    def after(self, part, old, new):
        """The differences once `old` in one input is `new`."""
        self.assertIn(old, self.real[part])
        return sd.check(**{**self.real, part: self.real[part].replace(old, new, 1)})

    def one(self, problems, *words):
        self.assertEqual(len(problems), 1, problems)
        for w in words:
            self.assertIn(w, problems[0])

    def test_the_page_is_right(self):
        self.assertEqual(sd.check(**self.real), [])

    def test_a_table_is_read(self):
        # A check that reads no rows would pass too.
        keys = [k for _, k, _ in sd.rows(self.real["doc"])]
        for k in ["updates.mode", "crawler.interface", "http.allowed_hosts", "cluster.listen"]:
            self.assertIn(k, keys)

    def test_a_changed_default(self):
        self.one(self.after("default_lines", "updates.wait_days 3", "updates.wait_days 5"),
                 "updates.wait_days", "the default is 5, the page has 3")
        self.one(self.after("default_lines", "search.trigram true", "search.trigram false"),
                 "search.trigram", "Off")

    def test_a_changed_default_the_page_words_itself(self):
        self.one(self.after("default_lines", "logging.file_max_age_days 14", "logging.file_max_age_days 30"),
                 "logging.file_max_age_days", "WORDED")

    def test_a_changed_default_that_only_the_file_sets(self):
        self.one(self.after("default_lines", "0.0.0.0:8091", "0.0.0.0:8092"),
                 "cluster.listen", "0.0.0.0:8092")

    def test_a_wrong_variable(self):
        self.one(self.after("doc", "`LODESTAR_WATCH_DIR`) |", "`LODESTAR_WATCH_FOLDER`) |"),
                 "watch.folder", "LODESTAR_WATCH_DIR")

    def test_a_variable_the_setting_lacks(self):
        self.one(self.after("doc", "| `crawler.paused` |", "| `crawler.paused` (`LODESTAR_PAUSED`) |"),
                 "crawler.paused", "None")

    def test_a_wrong_config_key(self):
        self.one(self.after("doc", "(`encryption` under `[fetch]`)", "(`encryption` under `[dht]`)"),
                 "crawler.encryption", "fetch.encryption")

    def test_a_renamed_label(self):
        for name, key in [("settings_crawler_paused_label", "crawler.paused"),
                          ("settings_updates_adv_window", "updates.window")]:
            messages = {**self.real["messages"], name: "Something else"}
            self.one(sd.check(**{**self.real, "messages": messages}), key, "Something else")

    def test_a_wrong_range(self):
        self.one(self.after("doc", "0 to 14.", "0 to 30."), "updates.wait_days", "0 to 14")
        self.one(self.after("doc", "up to 4,096", "up to 8,192"), "crawler.max_sockets", "4096")

    def test_a_missing_restart_note(self):
        self.one(self.after("doc", "1 to 65535. Applies after restart.", "1 to 65535."),
                 "network.dht_port", "needs a restart")

    def test_a_restart_note_that_is_not_so(self):
        self.one(self.after("doc", "| Search keeps working.", "| Applies after restart."),
                 "crawler.paused", "applies at once")

    def test_a_setting_that_is_gone(self):
        self.one(self.after("doc", "| `insights.digest_day` |", "| `insights.digest_date` |")[:1],
                 "insights.digest_date", "no such setting")

    def test_a_new_setting_needs_a_row_or_a_reason(self):
        text = self.real["index"]
        at = text.index("{")
        index = json.loads(text[at:])
        section = next(s for s in index["sections"] if s["section"] == "crawler")
        section["fields"].append({**section["fields"][0], "name": "brand_new"})
        section["schema"]["properties"]["brand_new"] = {"type": "boolean"}
        self.one(sd.check(**{**self.real, "index": text[:at] + json.dumps(index)}),
                 "crawler.brand_new", "LEFT_OUT")

    def test_a_second_row(self):
        row = next(l for l in self.real["doc"].splitlines() if l.startswith("| `crawler.paused`"))
        self.one(self.after("doc", row, f"{row}\n{row}"), "crawler.paused", "second row")


if __name__ == "__main__":
    unittest.main()
