#!/usr/bin/env python3
"""Tests for validate.py. Run: cd packaging/unraid && python3 -m unittest test_validate

The shipped templates must pass, and a template that still carries a field described as
"not used yet" (the old Hot path and Cold path fields) must be refused.
"""
import contextlib
import io
import re
import tempfile
import unittest
from pathlib import Path
from xml.sax.saxutils import escape

import validate

HERE = Path(__file__).parent
HOT = (
    '  <Config Name="Hot path (optional)" Target="/data/hot" Default="" Mode="rw" '
    'Description="Planned, not used yet. Optional." Type="Path" Display="advanced" Required="false"/>\n'
)


class ValidateTemplates(unittest.TestCase):
    def check_text(self, name: str, text: str) -> list[str]:
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / name
            path.write_text(text, encoding="utf-8")
            return validate.check(path, validate.TEMPLATES[name])

    def test_the_shipped_templates_pass(self):
        for name, rules in validate.TEMPLATES.items():
            self.assertEqual(validate.check(HERE / name, rules), [], name)

    def test_no_shipped_template_maps_the_split_paths(self):
        for name in validate.TEMPLATES:
            text = (HERE / name).read_text(encoding="utf-8")
            self.assertNotIn("/data/hot", text, name)
            self.assertNotIn("/data/cold", text, name)

    def test_the_gluetun_variant_keeps_its_network_loss_exit(self):
        # Without it, Lodestar stays in gluetun's old, dead network after gluetun restarts.
        name = "lodestar-gluetun.xml"
        text = (HERE / name).read_text(encoding="utf-8")
        self.assertIn('Target="LODESTAR_EXIT_ON_NETWORK_LOSS" Default="true"', text)
        dropped = re.sub(r"\s*<Config [^>]*LODESTAR_EXIT_ON_NETWORK_LOSS[^>]*>[^<]*</Config>", "", text)
        self.assertNotEqual(dropped, text)
        self.assertIn("variable LODESTAR_EXIT_ON_NETWORK_LOSS missing", self.check_text(name, dropped))
        # Without a restart policy the exit would leave it stopped: Unraid adds none.
        no_restart = text.replace(" --restart=unless-stopped", "")
        self.assertNotEqual(no_restart, text)
        self.assertIn("ExtraParams must contain --restart=unless-stopped with LODESTAR_EXIT_ON_NETWORK_LOSS",
                      self.check_text(name, no_restart))
        # The plain template never sets it: a host-network install mustn't exit.
        self.assertNotIn("LODESTAR_EXIT_ON_NETWORK_LOSS", (HERE / "lodestar.xml").read_text(encoding="utf-8"))

    def test_a_not_used_yet_field_is_refused(self):
        for name in ("lodestar.xml", "lodestar-gluetun.xml"):
            text = (HERE / name).read_text(encoding="utf-8")
            # Put the old field back, just before the PUID field.
            put_back = re.sub(r"(\s*<Config Name=\"PUID\")", "\n" + HOT.rstrip("\n") + r"\1", text, count=1)
            self.assertNotEqual(put_back, text, name)
            errors = self.check_text(name, put_back)
            self.assertTrue(any("not used yet" in e for e in errors), (name, errors))

    def test_the_refusal_ignores_letter_case(self):
        text = (HERE / "lodestar.xml").read_text(encoding="utf-8")
        # Replace the Web UI port's description, whatever it says.
        shouted = re.sub(r'(<Config Name="Web UI"[^>]*?Description=")[^"]*', r"\1Not Used Yet.", text, count=1)
        self.assertNotEqual(shouted, text)
        errors = self.check_text("lodestar.xml", shouted)
        self.assertTrue(any("not used yet" in e for e in errors), errors)

    def test_the_planned_peers_tcp_port_is_still_allowed(self):
        text = (HERE / "lodestar.xml").read_text(encoding="utf-8")
        self.assertIn("(planned)", text)
        self.assertEqual(self.check_text("lodestar.xml", text), [])


class RequiresAndOverview(unittest.TestCase):
    def broken(self, name: str, old: str, new: str) -> list[str]:
        text = (HERE / name).read_text(encoding="utf-8")
        self.assertIn(old, text, name)
        return ValidateTemplates.check_text(self, name, text.replace(old, new, 1))

    def test_a_missing_requires_element_is_refused(self):
        for name in validate.TEMPLATES:
            text = (HERE / name).read_text(encoding="utf-8")
            removed = re.sub(r"<Requires>.*?</Requires>\s*", "", text, flags=re.S)
            self.assertNotEqual(removed, text, name)
            errors = ValidateTemplates.check_text(self, name, removed)
            self.assertTrue(any("<Requires> element missing" in e for e in errors), (name, errors))

    def test_an_empty_gluetun_requires_is_refused(self):
        text = (HERE / "lodestar-gluetun.xml").read_text(encoding="utf-8")
        emptied = re.sub(r"<Requires>.*?</Requires>", "<Requires></Requires>", text)
        errors = ValidateTemplates.check_text(self, "lodestar-gluetun.xml", emptied)
        self.assertTrue(any("'gluetun'" in e for e in errors), errors)

    def test_a_requires_naming_another_container_is_refused(self):
        errors = self.broken("lodestar-gluetun.xml", "--network=container:gluetun", "--network=container:vpn")
        self.assertTrue(any("'vpn'" in e for e in errors), errors)

    def test_a_worker_requires_without_the_version_is_refused(self):
        errors = self.broken("lodestar-worker.xml", "Lodestar v0.6 or newer running as the main instance", "A Lodestar")
        self.assertTrue(any("v0.6" in e and "<Requires>" in e for e in errors), errors)

    def test_lodestar_may_leave_requires_empty(self):
        text = (HERE / "lodestar.xml").read_text(encoding="utf-8")
        blank = re.sub(r"<Requires>.*?</Requires>", "<Requires>  </Requires>", text, flags=re.S)
        self.assertEqual(ValidateTemplates.check_text(self, "lodestar.xml", blank), [])

    def test_every_way_to_join_another_containers_network_needs_requires(self):
        text = (HERE / "lodestar.xml").read_text(encoding="utf-8")
        forms = [
            ("<ExtraParams>--stop-timeout=60", "<ExtraParams>--net=container:vpn --stop-timeout=60"),
            ("<ExtraParams>--stop-timeout=60", "<ExtraParams>--network container:vpn --stop-timeout=60"),
            ("<ExtraParams>--stop-timeout=60", "<ExtraParams>--network=container:vpn --stop-timeout=60"),
        ]
        for old, new in forms:
            self.assertIn(old, text)
            errors = ValidateTemplates.check_text(self, "lodestar.xml", text.replace(old, new, 1))
            self.assertTrue(any("'vpn'" in e for e in errors), (new, errors))
        net = re.sub(r"<Network>.*?</Network>", "<Network>container:vpn</Network>", text, flags=re.S)
        self.assertNotEqual(net, text)
        errors = ValidateTemplates.check_text(self, "lodestar.xml", net)
        self.assertTrue(any("'vpn'" in e for e in errors), errors)

    def test_the_worker_overview_must_still_say_v0_6(self):
        errors = self.broken("lodestar-worker.xml", "Requires Lodestar v0.6+. ", "")
        self.assertTrue(any("Overview must say it requires" in e for e in errors), errors)

    def test_an_overview_whose_first_sentence_does_not_say_what_it_is_is_refused(self):
        errors = self.broken("lodestar.xml", "Lodestar crawls the BitTorrent DHT,", "Open the web UI first,")
        self.assertTrue(any("first sentence" in e for e in errors), errors)

    def test_an_empty_overview_is_refused(self):
        text = (HERE / "lodestar.xml").read_text(encoding="utf-8")
        emptied = re.sub(r"<Overview>.*?</Overview>", "<Overview></Overview>", text, flags=re.S)
        errors = ValidateTemplates.check_text(self, "lodestar.xml", emptied)
        self.assertTrue(any("<Overview> missing or empty" in e for e in errors), errors)


def interface_field(value: str, default: str | None = None) -> str:
    """The worker's crawl interface variable as an Unraid Config, value and Default as given."""
    default = value if default is None else default
    return (
        f'  <Config Name="VPN interface" Target="LODESTAR_DHT_INTERFACE" Default="{default}" Mode="rw" '
        'Description="Crawl only through this interface." Type="Variable" Display="advanced" '
        f'Required="false" Mask="false">{value}</Config>\n'
    )


def with_field(text: str, field: str) -> str:
    """Puts a Config in just before the closing tag."""
    put = text.replace("</Container>", field + "</Container>", 1)
    assert put != text
    return put


class TheWorkersCrawlInterface(unittest.TestCase):
    """serve refuses LODESTAR_DHT_INTERFACE, even blank (X-vpn-serve-env), and Unraid passes every
    declared variable, blank ones included: no main template may declare it."""

    MAIN = ("lodestar.xml", "lodestar-gluetun.xml")

    def errors(self, name: str, text: str) -> list[str]:
        return ValidateTemplates.check_text(self, name, text)

    def text(self, name: str) -> str:
        return (HERE / name).read_text(encoding="utf-8")

    def test_no_shipped_template_declares_it(self):
        for name in validate.TEMPLATES:
            self.assertNotIn("LODESTAR_DHT_INTERFACE", self.text(name), name)

    def test_a_main_template_with_the_blank_variable_is_refused_by_name(self):
        for name in self.MAIN:
            # The message names what is blank: the Default, the value or both.
            for value, default, blank in (("", "", "with an empty Default and value,"),
                                          ("  ", "", "with an empty Default and value,"),
                                          ("", "wg0", "with an empty value,"),
                                          ("wg0", "", "with an empty Default,"),
                                          ("wg0", "  ", "with an empty Default,")):
                errors = self.errors(name, with_field(self.text(name), interface_field(value, default)))
                found = [e for e in errors if "LODESTAR_DHT_INTERFACE" in e]
                self.assertEqual(len(found), 1, (name, value, default, errors))
                message = found[0]
                self.assertIn(f"but {name} runs the main Lodestar", message)
                self.assertIn(f"declares LODESTAR_DHT_INTERFACE {blank}", message)
                self.assertIn("refuses to start", message)
                # How the option is had instead: the main Lodestar's setting, and on a worker the
                # variable a user adds by hand.
                self.assertIn("crawler.interface", message)
                self.assertIn("Settings, Crawler", message)
                self.assertIn("Add another Path, Port, Variable, Label or Device", message)
                # Nothing else is wrong with the template.
                self.assertEqual(len(errors), 1, (name, errors))

    def test_a_main_template_with_a_value_is_refused_too(self):
        # serve refuses any value, so a filled-in default breaks the start just the same.
        for name in self.MAIN:
            errors = self.errors(name, with_field(self.text(name), interface_field("wg0")))
            self.assertEqual(len(errors), 1, (name, errors))
            self.assertIn("declares LODESTAR_DHT_INTERFACE,", errors[0])
            self.assertNotIn("with an empty", errors[0])

    def test_a_main_template_running_serve_by_name_is_refused(self):
        text = self.text("lodestar.xml").replace("<PostArgs/>", "<PostArgs>serve</PostArgs>", 1)
        self.assertIn("<PostArgs>serve</PostArgs>", text)
        errors = self.errors("lodestar.xml", with_field(text, interface_field("")))
        self.assertTrue(any("LODESTAR_DHT_INTERFACE" in e for e in errors), errors)

    def test_setting_it_in_extra_params_is_refused(self):
        for name in self.MAIN:
            text = self.text(name)
            put = text.replace("<ExtraParams>", "<ExtraParams>-e LODESTAR_DHT_INTERFACE= ", 1)
            self.assertNotEqual(put, text)
            errors = self.errors(name, put)
            self.assertTrue(any(e.startswith("ExtraParams sets LODESTAR_DHT_INTERFACE") and name in e
                                for e in errors), (name, errors))

    def with_post_args(self, name: str, post_args: str) -> str:
        """The template with its PostArgs set, and the blank interface variable declared."""
        text = re.sub(r"<PostArgs\s*/>|<PostArgs>.*?</PostArgs>",
                      lambda _: f"<PostArgs>{escape(post_args)}</PostArgs>", self.text(name), count=1, flags=re.S)
        self.assertIn("<PostArgs>", text, name)
        return with_field(text, interface_field(""))

    def test_the_worker_command_is_found_after_lodestars_options(self):
        # lodestar's only option before its subcommand that takes a value is --config PATH
        # (crates/lodestar/src/cli/mod.rs); either form runs the worker.
        for post_args in ("worker", "--config /x worker", "--config=/x worker", "  worker  ",
                          '--config "/a b" worker', "worker --config /x"):
            self.assertTrue(validate.runs_worker(post_args), post_args)
            for name in validate.TEMPLATES:
                errors = self.errors(name, self.with_post_args(name, post_args))
                self.assertFalse(any("LODESTAR_DHT_INTERFACE" in e for e in errors), (name, post_args, errors))

    def test_anything_else_is_a_main_template(self):
        cases = [
            "", "serve", "--config /x serve", "--config=/x", "--config /x",
            # Fails safe: lodestar refuses each of these or runs no worker, and the stricter rule applies.
            "--verbose worker",          # an option lodestar doesn't have
            "-c /x worker",              # no short form either
            "--config",                  # --config without its value
            "--config -x worker",        # lodestar reads -x as an option and refuses
            "--config=/x --config /y worker",  # refuses --config given twice
            "--config= worker",          # refuses an empty value
            '--config "" worker',
            "-- worker",                 # after --, lodestar takes no subcommand
            "--help worker",             # prints help and exits
            '--config "/x worker',       # can't be split
            "workers", "Worker",
            "--config - worker",         # deliberately stricter: lodestar's parser takes a lone "-"
            # Shell syntax: shlex doesn't split it as a shell does, so it reads as a main template.
            "--config /x; worker",       # the shell runs serve, then a command named worker
            "--config=/x; worker",
            "--config /x\nworker",
            "--config /x\rworker",
            "--config /x & worker",
            "--config /x | worker",
            "--config /x && worker",
            "--config /x > /y worker",
            "--config /x < /y worker",
            "--config $(echo) worker",
            "--config `echo` worker",
            "--config $X worker",
            "--config /x #c worker",     # the shell drops everything after the comment
            "--config (x) worker",
            "--config {/a,/b} worker",
            "--config /x* worker",
            "--config /x? worker",
            "--config /[x] worker",
            '--config "/a;b" worker',    # even quoted: the check doesn't parse quotes
        ]
        for post_args in cases:
            self.assertFalse(validate.runs_worker(post_args), post_args)
            errors = self.errors("lodestar-worker.xml", self.with_post_args("lodestar-worker.xml", post_args))
            found = [e for e in errors if "LODESTAR_DHT_INTERFACE" in e]
            self.assertEqual(len(found), 1, (post_args, errors))
            self.assertIn("but lodestar-worker.xml runs the main Lodestar", found[0])

    def test_a_worker_with_its_own_entrypoint_is_a_main_template(self):
        # PostArgs then goes to another program, so `worker` there says nothing about lodestar.
        name = "lodestar-worker.xml"
        text = self.with_post_args(name, "worker").replace("<ExtraParams>", "<ExtraParams>--entrypoint=/bin/sh ", 1)
        self.assertIn("--entrypoint=/bin/sh", text)
        errors = self.errors(name, text)
        self.assertTrue(any("declares LODESTAR_DHT_INTERFACE" in e for e in errors), errors)

    def test_a_worker_with_shell_syntax_in_extra_params_is_a_main_template(self):
        # Unraid puts ExtraParams unquoted before the image and PostArgs, so shell syntax there
        # can drop `worker` from the command line and start serve.
        name = "lodestar-worker.xml"
        for extra in ("ghcr.io/dvortsis/lodestar-v2:latest #", "ghcr.io/dvortsis/lodestar-v2:latest;",
                      "ghcr.io/dvortsis/lodestar-v2:latest &amp;&amp; true"):
            text = self.with_post_args(name, "worker").replace("<ExtraParams>", f"<ExtraParams>{extra} ", 1)
            errors = self.errors(name, text)
            self.assertTrue(any("declares LODESTAR_DHT_INTERFACE" in e for e in errors), (extra, errors))

    def test_the_worker_template_may_declare_it_blank(self):
        # The worker reads a blank value as unset (X-vpn-bind-worker).
        name = "lodestar-worker.xml"
        for value in ("", "wg0"):
            self.assertEqual(self.errors(name, with_field(self.text(name), interface_field(value))), [], value)

    def test_the_whole_run_fails_on_a_main_template_with_the_blank_variable(self):
        with tempfile.TemporaryDirectory() as d:
            for name in validate.TEMPLATES:
                text = self.text(name)
                if name == "lodestar.xml":
                    text = with_field(text, interface_field(""))
                (Path(d) / name).write_text(text, encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = validate.main(Path(d))
        self.assertEqual(code, 1)
        self.assertIn("lodestar.xml: Config 'VPN interface' declares LODESTAR_DHT_INTERFACE with an empty Default "
                      "and value, but lodestar.xml runs the main Lodestar", out.getvalue())
        self.assertIn("lodestar.xml: FAIL", out.getvalue())
        self.assertIn("lodestar-gluetun.xml: ok", out.getvalue())


class EveryTemplateIsChecked(unittest.TestCase):
    def test_the_real_folder_passes_as_a_whole(self):
        self.assertEqual(validate.unlisted(HERE), [])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(validate.main(), 0)

    def test_an_unlisted_template_is_refused_by_name(self):
        with tempfile.TemporaryDirectory() as d:
            for name in validate.TEMPLATES:
                (Path(d) / name).write_text("<Container/>", encoding="utf-8")
            (Path(d) / "lodestar-new.xml").write_text("<Container/>", encoding="utf-8")
            errors = validate.unlisted(Path(d))
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = validate.main(Path(d))
        self.assertEqual(code, 1)
        self.assertIn("lodestar-new.xml", out.getvalue())
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("lodestar-new.xml", errors[0])


if __name__ == "__main__":
    unittest.main()
