"""pia-login.sh's choice of PIA region (X-pia-login-case, X-pia-region-id-check):
a server name and a region id pass exactly when the fleet's reviewed step
(infra/pia-bridge/vm/pia-wireguard.sh) would accept them. Capitals in server
names are accepted and lowercased; nothing else is added. A region the step
would refuse is skipped alone, and a region given by hand must be exactly one
of those offered. Offline: the functions run in bash on a local server list,
no network."""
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


def region_offered(rid: str, offered) -> subprocess.CompletedProcess:
    return subprocess.run(["bash", "-c", "set -Eeuo pipefail\n" + function("region_offered")
                           + 'region_offered "$@"', "_", rid, *offered], capture_output=True)


def step_region_rule() -> str:
    # The step's region-id rule, as its own text has it.
    m = re.search(r"^\[\[ \$region =~ (\S+) \]\] \|\| fail 10$", STEP.read_text(), re.M)
    assert m, "the step's region-id check was not found in pia-wireguard.sh"
    return m.group(1)


def step_accepts_id(rid: str) -> bool:
    # The step's rule run as the step runs it: bash, LC_ALL=C, on the exact id.
    r = subprocess.run(["bash", "-c", 'export LC_ALL=C\nregion=$1\n[[ $region =~ $2 ]]', "_",
                        rid, step_region_rule()], capture_output=True)
    return r.returncode == 0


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

# Region ids: the step takes [a-z0-9_-], 1-64 bytes, and nothing else.
GOOD_IDS = ["us_newyork", "us-brooklyn", "us_new_jersey", "a", "0", "_", "-", "x" * 64,
            "9-_z", "us_atlanta2"]
BAD_IDS = ["", "x" * 65, "US_X", "Us_newyork", "us_newYork", "us x", "us.x", "us/x", "us\\x",
           "us\tx", "us\nx", "us\rx", "\nus_x", "us_x ", " us_x", "us:x", "us;id", "$(id)",
           "us*", "us_.*", "us_[a]", "../x", "é", "us_é", "us_ı", "İ", "\u212a", "Ａ", "us\x1bx",
           "us\x7fx", "us,x", "us@x", "us+x", "us=x", "us'x", 'us"x', "us`x", "us~x"]
# An id with a trailing newline: the step reads its region file with $(<...),
# which drops it and would look up another id, so jq's \z refuses it outright.
TRAILING_NEWLINE_IDS = ["us_x\n", "us_x\n\n"]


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
        # The region-id rule: the step's bash pattern under LC_ALL=C, copied into
        # jq with \A and \z for its ^ and $.
        # The step sets LC_ALL=C for its whole run, before it checks the id.
        lc_all = re.search(r"^export LC_ALL=C\b", step, re.M)
        self.assertIsNotNone(lc_all)
        self.assertLess(lc_all.start(), step.index("[[ $region =~ "))
        rule = step_region_rule()
        self.assertEqual(rule, "^[a-z0-9_-]{1,64}$")
        self.assertIn('(.id | type == "string" and test("\\\\A' + rule[1:-1] + '\\\\z"))',
                      function("us_wg_regions"))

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

    def test_a_hostile_region_id_adds_no_region(self):
        # An id can't add a region of its own by holding a newline or a tab:
        # the step refuses such an id, so it's skipped, and @tsv still keeps
        # every row on one line.
        r = us_wg_regions({"regions": [region("us_a\nus_injected", "A401"),
                                       region("us_b\tus_tab", "B401"),
                                       region("us_c", "Bad\nName"),
                                       region("us_d", "D401")]})
        self.assertEqual(r.returncode, 0, r)
        self.assertEqual(r.stdout.decode(), "us_d\n")
        self.assertIn("| @tsv)?'", function("us_wg_regions"))

    def test_one_malformed_us_region_leaves_the_good_ones_offered(self):
        for bad in BAD_IDS + TRAILING_NEWLINE_IDS + ["us\x00x"]:
            with self.subTest(bad=repr(bad)):
                r = us_wg_regions({"regions": [region("us_newyork", "NewYork401"),
                                               region(bad, "Bad401"),
                                               region("us_atlanta", "Atlanta402")]})
                self.assertEqual(r.returncode, 0, r)
                self.assertEqual(r.stdout.decode(), "us_atlanta\nus_newyork\n")

    def test_a_region_that_isnt_an_object_yields_no_region(self):
        # The step looks every id up with .regions[] | select(.id == $r), which
        # stops on such a region, so no id could get through it: none is offered.
        good = [region("us_newyork", "NewYork401"), region("us_atlanta", "Atlanta402")]
        for bad in [5, "x", True, False, [], [1], 0.5]:
            for servers in ([bad] + good, good[:1] + [bad] + good[1:], good + [bad]):
                with self.subTest(bad=bad, at=servers.index(bad)):
                    r = us_wg_regions({"regions": servers})
                    self.assertEqual(r.returncode, 0, r)
                    self.assertEqual(r.stdout, b"")

    def test_a_list_that_isnt_one_json_text_yields_no_region(self):
        # The step reads every JSON text on the line; an id counted once per
        # text could still be held twice, so a second text offers nothing.
        one = json.dumps({"regions": [region("us_x", "Toronto401", country="CA", port_forward=True)]})
        two = json.dumps({"regions": [region("us_x", "X401"), region("us_ok", "Ok401")]})
        for text in (one + " " + two, two + " " + two, two + " {}", two + " 5"):
            with self.subTest(text=text):
                r = us_wg_regions(text)
                self.assertEqual(r.returncode, 0, r)
                self.assertEqual(r.stdout, b"")
        self.assertEqual(us_wg_regions(two).stdout, b"us_ok\nus_x\n")

    def test_a_region_jq_cant_read_is_skipped_alone(self):
        good = [region("us_newyork", "NewYork401"), region("us_atlanta", "Atlanta402")]
        for bad in [None, {}, {"id": "us_x", "country": "US", "servers": "x"},
                    region("us_x", "X401", servers={"wg": {"a": 1}}),
                    region("us_x", "X401", servers={"wg": ["x"]}),
                    region("us_x", "X401", servers={"wg": True}),
                    region("us_x", "X401", servers={"wg": [None]}),
                    region("us_x", "X401", country={"a": 1}),
                    region("us_x", "X401", offline="no"),
                    region({"a": 1}, "X401")]:
            for servers in ([bad] + good, good[:1] + [bad] + good[1:], good + [bad]):
                with self.subTest(bad=bad, at=servers.index(bad)):
                    r = us_wg_regions({"regions": servers})
                    self.assertEqual(r.returncode, 0, r)
                    self.assertEqual(r.stdout.decode(), "us_atlanta\nus_newyork\n")

    def test_an_id_listed_twice_is_skipped(self):
        # The step takes the first region with the id and checks neither its
        # country, its status nor its port forwarding, so an id the list holds
        # twice is never offered, whichever entry comes first.
        for first, second in [(region("us_x", "Toronto401", country="CA", port_forward=True),
                               region("us_x", "X401")),
                              (region("us_x", "X401"),
                               region("us_x", "Toronto401", country="CA", port_forward=True)),
                              (region("us_x", "X401", offline=True), region("us_x", "X402")),
                              (region("us_x", "X401"), region("us_x", "X402")),
                              ({"id": "us_x"}, region("us_x", "X401"))]:
            with self.subTest(first=first, second=second):
                r = us_wg_regions({"regions": [first, region("us_ok", "Ok401"), second]})
                self.assertEqual(r.returncode, 0, r)
                self.assertEqual(r.stdout.decode(), "us_ok\n")

    def test_ids_the_step_refuses_are_skipped(self):
        servers = {"regions": [region(rid, f"Ok{i}") for i, rid in
                               enumerate(GOOD_IDS + BAD_IDS + TRAILING_NEWLINE_IDS + ["us\x00x"])]}
        r = us_wg_regions(servers)
        self.assertEqual(r.returncode, 0, r)
        self.assertEqual(sorted(r.stdout.decode().splitlines()), sorted(GOOD_IDS))

    def test_the_id_rule_agrees_with_the_step_on_every_id(self):
        # The step's own pattern, run as the step runs it, is the oracle. (NUL
        # bytes can't reach bash's argv; the list test above covers them.)
        for rid in GOOD_IDS + BAD_IDS:
            with self.subTest(rid=repr(rid)):
                offered = us_wg_regions({"regions": [region(rid, "Ok401")]}).stdout.decode()
                self.assertEqual(offered == rid + "\n", step_accepts_id(rid))
                self.assertEqual(step_accepts_id(rid), rid in GOOD_IDS)

    def test_a_region_given_by_hand_must_be_exactly_an_offered_one(self):
        offered = ["us_atlanta", "us_newyork"]
        for rid in offered:
            with self.subTest(rid=rid):
                self.assertEqual(region_offered(rid, offered).returncode, 0)
        # A pattern, a prefix, a different case or a second line never matches:
        # the old grep -x read the id as a pattern and took several of these.
        for rid in ["", "us_.*", "us_[a-z]*", ".*", "us_a.*", "us_atlanta\nzz", "zz\nus_newyork",
                    "us_atlant", "us_atlantaa", "US_ATLANTA", " us_atlanta", "us_atlanta ",
                    "us_newyork\n", "^us_newyork$", "us_newyor[k]", "-x"]:
            with self.subTest(rid=repr(rid)):
                r = region_offered(rid, offered)
                self.assertEqual(r.returncode, 1, r)
        self.assertEqual(region_offered("us_atlanta", []).returncode, 1)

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
        self.assertIn('region_offered "$region" "${regions[@]}" || { echo "unknown or unsuitable region:', text)
        self.assertNotIn("grep -qx", text)


if __name__ == "__main__":
    unittest.main()
