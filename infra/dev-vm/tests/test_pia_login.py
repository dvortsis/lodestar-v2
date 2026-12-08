"""pia-login.sh's choice of PIA region (X-pia-login-case): a server name passes
exactly when the fleet's reviewed step (infra/pia-bridge/vm/pia-wireguard.sh)
would accept it. Capitals are accepted and lowercased; nothing else is added.
Offline: the functions run in bash on a local server list, no network."""
import json
import pathlib
import re
import subprocess
import unittest

HERE = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = HERE / "pia-login.sh"
STEP = HERE.parent / "pia-bridge" / "vm" / "pia-wireguard.sh"


def function(name: str) -> str:
    m = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", SCRIPT.read_text(), re.S | re.M)
    assert m, f"{name}() was not found in pia-login.sh"
    return m.group(0)


def server_name(cn: str) -> subprocess.CompletedProcess:
    # A non-C locale in the caller must not widen [a-z]: the function sets its own.
    return subprocess.run(["bash", "-c", function("server_name") + 'server_name "$1"', "_", cn],
                          capture_output=True, env={"PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8"})


def us_wg_regions(servers) -> subprocess.CompletedProcess:
    text = servers if isinstance(servers, str) else json.dumps(servers)
    return subprocess.run(["bash", "-c", "set -Eeuo pipefail\n" + function("server_name")
                           + function("us_wg_regions") + "us_wg_regions"],
                          input=text.encode(), capture_output=True)


def region(rid, cn, **kw):
    r = {"id": rid, "country": "US", "offline": False, "port_forward": False,
         "servers": {"wg": [{"ip": "192.0.2.10", "cn": cn}]}}
    r.update(kw)
    return r


# The step's own test lists (infra/pia-bridge/tests/test_vm_step.py), plus
# capitals in every place a name can hold one.
GOOD = ["catest401", "Brooklyn402", "NewYork-Brooklyn401", "US-Brooklyn.Privacy.Network",
        "NEWYORK401", "a", "A", "x" * 63, "X" * 63, ".".join(["a" * 63] * 3) + "." + "b" * 61,
        ".".join(["A" * 63] * 3) + "." + "B" * 61, "b-1.c-2", "B-1.C-2", "0", "9z.Z9"]
BAD = ["", "a" * 64, "A" * 64, ".".join(["a" * 63] * 4), ".".join(["A" * 63] * 4), "-lead", "-Lead",
       "trail-", "Trail-", "a.-b", "A.-B", "a-.b", "A-.B", "a..b", "A..B", ".a", ".A", "a.", "A.",
       "a:1", "x::1.2.3.4:", "a/b", "evil@host", "a b", "A B", "a\tb", "a\nb", "a\rb", "a\x1bb",
       "a_b", "A_B", "a%2fb", "a?b", "a#b", "a\\b", "é.example", "É.example", "aıb", "AİB",
       "K", "[::1]", "a;id", "$(id)", "abc\n", "\nabc", "ABC\n", "a.b\n:1.2.3.4:", "a*", "a+b",
       "a,b", "a=b", "a~b", "a'b", 'a"b', "a`b", "Ａ"]


class RegionChoiceTest(unittest.TestCase):
    def test_capitalised_names_pass_and_come_out_lower_case(self):
        for cn in GOOD:
            with self.subTest(cn=cn):
                r = server_name(cn)
                self.assertEqual(r.returncode, 0, r)
                self.assertEqual(r.stdout.decode(), cn.lower() + "\n")
                self.assertEqual(r.stderr, b"")

    def test_names_with_any_other_character_or_shape_fail(self):
        for cn in BAD:
            with self.subTest(cn=repr(cn)):
                r = server_name(cn)
                self.assertEqual(r.returncode, 1, r)
                self.assertEqual(r.stdout, b"")

    def test_the_check_is_the_steps_own(self):
        # The hostname shape is copied from the reviewed step, character for
        # character, so the two can't drift apart unnoticed.
        step = STEP.read_text()
        label = re.search(r"^LABEL='([^']*)'$", step, re.M).group(1)
        self.assertIn(r'test("\\A[A-Za-z0-9.-]{1,253}\\z")', step)
        self.assertIn("wg_cn=${wg_cn,,}", step)
        fn = function("server_name")
        self.assertIn(f"local label='{label}'", fn)
        self.assertIn(r'local hostname_re="^$label(\.$label)*\$"', fn)
        self.assertIn("[[ $1 =~ ^[A-Za-z0-9.-]{1,253}$ ]]", fn)
        self.assertIn("name=${1,,}", fn)
        self.assertIn("local LC_ALL=C", fn)
        self.assertIn(r'test("\\A[A-Za-z0-9.-]{1,253}\\z")', function("us_wg_regions"))

    def test_us_regions_with_capitalised_server_names_are_chosen(self):
        servers = {"regions": [
            region("us_newyork", "NewYork401"),
            region("us-brooklyn", "Brooklyn402"),
            region("us_new_jersey", "newjersey403"),
            region("us_atlanta", "US-Atlanta.Privacy.Network"),
        ]}
        r = us_wg_regions(servers)
        self.assertEqual(r.returncode, 0, r)
        self.assertEqual(r.stdout.decode().split("\n"),
                         ["us-brooklyn", "us_atlanta", "us_new_jersey", "us_newyork", ""])

    def test_regions_are_filtered_as_before(self):
        servers = {"regions": [
            region("us_ok", "Ok401"),
            region("ca_toronto", "Toronto401", country="CA"),
            region("us_offline", "Offline401", offline=True),
            region("us_pf", "Pf401", port_forward=True),
            region("us_nowg", "x", servers={"wg": []}),
            region("us_noservers", "x", servers={}),
            region(7, "Num401"),
            region(None, "Null401"),
            region("us_numcn", 401),
            region("us_nullcn", None),
            region("us_listcn", ["a"]),
            # NUL bytes can't reach bash's argv, so they're tested here only.
            region("us_nul", "a\x00b"),
            region("us_nulport", "A\u0000:1.2.3.4:"),
        ] + [region(f"us_bad{i}", cn) for i, cn in enumerate(BAD)]}
        r = us_wg_regions(servers)
        self.assertEqual(r.returncode, 0, r)
        self.assertEqual(r.stdout.decode(), "us_ok\n")

    def test_a_hostile_region_id_stays_on_one_line(self):
        # An id can't add a region of its own by holding a newline or a tab.
        r = us_wg_regions({"regions": [region("us_a\nus_injected", "A401"),
                                       region("us_b\tus_tab", "B401"),
                                       region("us_c", "Bad\nName")]})
        self.assertEqual(r.returncode, 0, r)
        self.assertEqual(r.stdout.decode().split("\n"), ["us_a\\nus_injected", "us_b\\tus_tab", ""])

    def test_an_unusable_list_yields_no_region(self):
        for servers in ("<html>", "", "{}", {"regions": []}, {"regions": "x"}, {"regions": [{"id": "us_x"}]}):
            with self.subTest(servers=servers):
                r = us_wg_regions(servers)
                self.assertEqual(r.returncode, 0, r)
                self.assertEqual(r.stdout, b"")

    def test_the_script_chooses_regions_with_these_functions(self):
        text = SCRIPT.read_text()
        self.assertIn('mapfile -t regions < <(us_wg_regions <<<"$servers")', text)
        self.assertNotIn('test("^[a-z0-9.-]{1,253}$")', text)


if __name__ == "__main__":
    unittest.main()
