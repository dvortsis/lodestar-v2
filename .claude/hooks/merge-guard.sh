#!/usr/bin/env bash
# PreToolUse guard: only the build runner merges or writes to main
# (runner/README.md, "Who merges"). The runner creates ~/.lodestar-runner
# when it starts; slice sessions and other sessions don't have it, so their
# merge, auto-merge and push-to-main calls are refused here. Exit 2 blocks
# the call and shows the message to the session. When the guard can't read a
# call (no jq or Python, a reading that fails), it refuses what names a push,
# gh, GitHub or a guarded setting, and lets the rest through, so a broken
# hook can't stall the runner. (A bash syntax error
# would exit 2 and block every call; CI runs `bash -n` on this file and
# .github/scripts/test_merge_guard.py.)
#
# Tags, releases, release lines, environments, rulesets, the release
# workflow and approving a workflow run are refused for every session, the
# runner included: only the owner tags, releases, cuts release lines and
# approves runs, by hand (X-sec-S5-05-07, X-sec-S5-08-09). That check runs
# before the runner's exemption. Every change to a release is refused, for
# the runner too: the release run publishes, on the owner's approval
# (docs/owner-decisions.md §2.130). A comment holding an operator
# instruction is refused for every session but the runner (X-sec-S5-08-09).
# It reads the command as shell words (TAG_CHECK, Python's shlex, including
# the commands inside `sh -c "..."`), and refuses a ref, a path or a flag it
# can't read (X-sec-SD-18-20).
#
# The tools of a GitHub MCP server are judged by the same rules
# (X-guard-mcp-tools): reads and a session's ordinary writes go through,
# files, branches, comments and merges are judged by their input, and any
# other tool is refused for every session.

input=$(cat)
refuse_tag() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 No session pushes tags or release lines, creates releases, runs the release workflow, approves workflow runs, or changes environments or rulesets; the owner does. (Text that only mentions such a command: write the text with the Write tool, then pass the file: \`git commit -F <file>\`, \`gh api … -F body=@<file>\`. A ref in a variable or a substitution: write it out.)" >&2
  exit 2
}

# What the guard refuses to let through unread, besides pushes and gh.
GUARDED='publish_release|api\.github\.com|graphql|remote\..*(push|mirror)|--mirror|followtags|alias\.'

if ! tool=$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null); then
  # No jq, or no JSON: refuse what names a push, gh, GitHub or a guarded
  # setting, as written there (a line's start is `\n`), and another server's
  # tool that names a repository. Reading and committing still work.
  why="the guard couldn't read this call."
  command -v jq >/dev/null || why="jq is missing, so the guard couldn't read this call: install jq."
  if printf '%s' "$input" | grep -Eiq -e '(^|[^[:alnum:]_.-]|\\[nrt])(gh|push|send-pack)([^[:alnum:]_-]|$)' \
       -e "$GUARDED" -e 'mcp__[^"]*github'; then
    refuse_tag "$why"
  fi
  case "$input" in *mcp__*)
    case "$input" in *'"owner"'*) case "$input" in *'"repo"'*) refuse_tag "$why" ;; esac ;; esac ;;
  esac
  exit 0
fi

# Exit 2: refused for every session. Exit 3: a merge or a push to main, and
# exit 4: a comment, both refused for every session but the runner. The
# reason is printed.
TAG_CHECK=$(cat <<'PY'
import json, os, re, shlex, sys, urllib.parse

OPS = ";&|()<>"
BLANK = re.compile(r"[ \t\r\n]")  # what ends a word here and in shlex: not a no-break space
WORD_OR_OP = re.compile(r"[;&|()<>]+|[^\s;&|()<>]+")


def scan(text):
    """The text with comments removed (a `#` that starts a word, outside
    quotes, to the end of its line), each unquoted newline made `;`, and
    $'...' written so that shlex reads it as one word."""
    out, quote, prev, i = [], None, "\n", 0
    while i < len(text):
        c = text[i]
        if quote:
            # Inside "..." and $'...' a backslash escapes the next character.
            if c == "\\" and quote in ('"', "$'") and i + 1 < len(text):
                if quote == "$'":
                    e = text[i + 1]
                    out.append("'\"'\"'" if e == "'" else {"n": "\n", "t": "\t"}.get(e, c + e))
                    i += 2
                    continue
                out.append(c + text[i + 1])
                i += 2
                continue
            if c == quote[-1]:
                quote = None
            out.append(c)
        elif c == "$" and text[i + 1:i + 2] == "'":
            quote = "$'"
            out.append("$'")
            i += 2
            prev = "'"
            continue
        elif c in "'\"":
            quote = c
            out.append(c)
        elif c == "\\" and i + 1 < len(text):
            # An escaped character is part of a word, never a space before a comment.
            out.append(c + text[i + 1])
            i += 2
            prev = "x"
            continue
        elif c == "#" and (prev in " \t\r\n" or prev in OPS):
            end = text.find("\n", i)
            i = len(text) if end < 0 else end
            prev = "\n"
            continue
        elif c == "\n":
            out.append(" ; ")
        else:
            out.append(c)
        prev = c
        i += 1
    return "".join(out)


def split(text):
    """Shell words, with each operator its own word; ValueError when a quote
    stays open."""
    lex = shlex.shlex(text, posix=True, punctuation_chars=OPS)
    lex.whitespace_split = True
    lex.commenters = ""
    return list(lex)


def words(text):
    """split(), or for text it can't read (an apostrophe in a heredoc) the
    text cut on spaces and operators."""
    try:
        return split(text)
    except ValueError:
        return [t.strip("'\"") for t in WORD_OR_OP.findall(text)]


DELIMITER = re.compile(r"(?<!<)<<(?!<)-?[ \t]*(?:(['\"])([^'\"\n]+)\1|(\\)?([\w.-]+))")
GUARDED = re.compile(r"(?<![\w.-])(gh|push)(?![\w-])|publish_release|api\.github\.com|graphql", re.I)


def heredocs(text):
    """(the text without its heredocs' bodies, the bodies the shell expands:
    those whose delimiter has no quote)."""
    lines = text.split("\n")
    last = {line.strip(): k for k, line in enumerate(lines)}
    rest, open_bodies, i = [], [], 0
    while i < len(lines):
        line = lines[i]
        rest.append(line)
        i += 1
        for m in DELIMITER.finditer(line) if "<<" in line else ():
            quoted, end = m.group(1) or m.group(3), (m.group(2) or m.group(4)).strip()
            if last.get(end, -1) < i:
                continue  # nothing ends it: not a heredoc
            start = i
            while lines[i].strip() != end:
                i += 1
            if not quoted:
                open_bodies.append("\n".join(lines[start:i]))
            i += 1
    return "\n".join(rest), open_bodies


def unread(whole):
    """Whether the shell's own reading of the command (heredoc texts aside)
    leaves a quote open while the text names something the hook guards."""
    if not GUARDED.search(whole):
        return False
    text, stack, prev, i = heredocs(whole)[0], [], "\n", 0
    while i < len(text):
        c, top = text[i], stack[-1] if stack else ""
        if c == "\\" and top != "'":
            prev, i = "x", i + 2
            continue
        if top in ("'", "$'"):
            if c == "'":
                stack.pop()
        elif c == "`" and "`" in stack:
            del stack[len(stack) - 1 - stack[::-1].index("`"):]
        elif c == "`" or text.startswith("$(", i):
            # What it holds is read on its own, inside "..." too.
            stack.append("`" if c == "`" else "(")
            i += c == "$"
        elif top == '"':
            if c == '"':
                stack.pop()
        elif c in "'\"" or text.startswith("$'", i):
            stack.append(c if c != "$" else "$'")
            i += c == "$"
        elif c == "(":
            stack.append(c)
        elif c == ")" and top == "(":
            stack.pop()
        elif c == "#" and (prev in " \t\r\n" or prev in OPS):
            end = text.find("\n", i)
            i = len(text) if end < 0 else end
            prev = "\n"
            continue
        prev = c
        i += 1
    return any(q in ("'", '"', "$'") for q in stack)


def ticks(script):
    """What the shell runs from between backticks: outside single quotes,
    comments and heredocs, and in a heredoc whose delimiter has no quote."""
    rest, open_bodies = heredocs(script)
    text = scan(rest)
    out, start, quote, outer, i = [], None, None, None, 0
    while i < len(text):
        c = text[i]
        if c == "\\" and quote != "'":
            i += 2
            continue
        if c == "`" and quote != "'":
            if start is None:
                start, outer, quote = i + 1, quote, None
            else:
                out.append(text[start:i])
                start, quote = None, outer
        elif quote:
            quote = None if c == quote else quote
        elif c in "'\"":
            quote = c
        i += 1
    for body in open_bodies:
        out += re.sub(r"\\.", " ", body, flags=re.S).split("`")[1::2]
    return out


def redirection(w):
    """`>`, `2>&`, `<<<`, `&>` and the like: not a command separator."""
    return bool(w) and set(w) <= set("<>&|") and ("<" in w or ">" in w)


class Command(list):
    """A command's words. `run`: the shell runs it as it stands here, and it
    isn't a line of a heredoc or a quoted text that may be prose."""

    def __init__(self, words=(), run=False):
        super().__init__(words)
        self.run = run


def commands(text, depth=0, script=None):
    """The commands in `text`. A word holding spaces (the script of
    `sh -c "..."`, a quoted `$(...)`) is also read as commands of its own;
    the command it stands in goes on after it. So is what stands between
    backticks in `script`, the shell text as written; a caller gives it for
    what the shell runs. `eval` and `env -S` join their words first."""
    if depth > 20:
        raise RecursionError("too many scripts in scripts")
    run = script is not None
    cmd, out, toks, i = [], [], words(text), 0
    while i < len(toks):
        w = toks[i]
        i += 1
        if redirection(w):
            # Drop the redirection, its target (or heredoc delimiter) and a
            # file-descriptor number just before it; the command goes on.
            if cmd and cmd[-1].isdigit():
                cmd.pop()
            if i < len(toks) and not (set(toks[i]) <= set(OPS)):
                i += 1
            continue
        if w and set(w) <= set(OPS):
            if cmd:
                out.append(Command(cmd, run))
            cmd = []
        elif w:
            cmd.append(w)
    if cmd:
        out.append(Command(cmd, run))
    for k, t in enumerate(toks):
        if BLANK.search(t):
            # A word after `-c` is a script; any other is as likely prose.
            shell = k > 0 and re.fullmatch(r"-\w*c", toks[k - 1]) is not None
            out += commands(scan(t), depth + 1, t if shell and run else None)
    for t in ticks(script) if script else ():
        out += commands(scan(t), depth + 1, t)
    for c in list(out):
        for k, w in enumerate(c):
            if os.path.basename(w) == "eval" or (w in ("-S", "--split-string") and "env" in map(os.path.basename, c[:k])):
                if any(BLANK.search(x) for x in c[k + 1:]):
                    joined = " ".join(c[k + 1:])
                    out += commands(joined, depth + 1, joined if run else None)
    return out


BAD_KEY = re.compile(r"push\.followtags|remote\..+\.(push|mirror)")


def bad_config(key):
    """A `key` or `key=value` that changes what a push sends, or an alias
    that pushes."""
    name, _, value = key.partition("=")
    return BAD_KEY.fullmatch(name.lower()) is not None or (
        name.lower().startswith("alias.") and "push" in value.lower())


def unreadable(word):
    """A variable, a command substitution or a pattern: the hook can't tell what it names."""
    return any(c in word for c in "$`*")


# A brace group the shell spreads into several words: `{a,b}`, `{1..3}`.
SPREAD = re.compile(r"\{(?:[^{},.]|\.(?!\.))*(?:,|\.\.)[^{}]*\}")


def bad_ref(part):
    p = part.lstrip("+")
    # A brace group and the patterns `?` and `[` can't be read either.
    if unreadable(p) or any(c in p for c in "{}?["):
        return True
    p = re.sub(r"^refs/", "", p)
    # A tag, a version (what the release workflow takes as a tag), or a
    # release line as the rulesets define it (release/v*.*): a dot after v.
    # A branch like v2-topic or release/v052-rc1 is neither.
    return (p.startswith("tags/") or re.match(r"v[0-9]+\.", p) is not None
            or re.match(r"(heads/)?release/v[^/]*\.", p) is not None)


def long_option(a, names):
    """`--tag`, `--mirr=x`: git takes any unambiguous prefix of a long option."""
    opt = a[2:].split("=", 1)[0] if a.startswith("--") else ""
    return bool(opt) and any(n.startswith(opt) for n in names)


def positionals(args, value_opts):
    out, i = [], 0
    while i < len(args):
        a = args[i]
        if a in value_opts:
            i += 2
            continue
        if not a.startswith("-"):
            out.append(a)
        i += 1
    return out


def is_main(part):
    return re.sub(r"^(refs/)?heads/", "", part.lstrip("+")) == "main"


NAMELESS = "this session may not run a git or gh command named by a variable or a brace group; write it out."
FED = "this session may not run a git or gh command whose words xargs or parallel supply."
# Judged only for a command the shell runs as it stands (Command.run).
SEND_PACK = "this session may not run git send-pack; use git push."
SEND_PACK_IF_RUN = SEND_PACK + " Write its text to a file if you only mention it."
IF_RUN = {NAMELESS, FED, SEND_PACK_IF_RUN}
CONFIG = "this session may not set push.followTags, a remote's push refspecs, a mirror or an alias that pushes."


def bad_env_config(pair):
    """`--config-env=key=NAME`: the value is in a variable, so any alias counts."""
    return bad_config(pair) or pair.lower().startswith("alias.")


def check_git(args, fed):
    i = 0
    while i < len(args):
        a = args[i]
        if a == "-c" and i + 1 < len(args):
            if bad_config(args[i + 1]):
                return CONFIG
            i += 2
            continue
        if (a.startswith("-c") and len(a) > 2 and bad_config(a[2:])) or (
                a.startswith("--config-env=") and bad_env_config(a[len("--config-env="):])):
            return CONFIG
        if a in ("-C", "--git-dir", "--work-tree", "--namespace", "--exec-path", "--config-env", "--attr-source") and i + 1 < len(args):
            if a == "--config-env" and bad_env_config(args[i + 1]):
                return CONFIG
            i += 2
            continue
        if a.startswith("-"):
            i += 1
            continue
        break
    if i >= len(args):
        return FED if fed else None
    sub, rest = args[i], args[i + 1:]
    if SPREAD.search(sub) or "$" in sub:
        return NAMELESS
    if sub == "config" and (any(bad_config(r) for r in rest if not r.startswith("-")) or (
            any(r.lower().startswith("alias.") for r in rest) and any("push" in r.lower() for r in rest))):
        return CONFIG
    if sub == "remote" and any(long_option(r, ("mirror",)) for r in rest):
        return CONFIG
    if sub == "send-pack":
        words = positionals(rest, {"--receive-pack", "--exec"})
        if not words:
            return None
        # In a text that only mentions it, the next word is seldom a remote.
        return SEND_PACK if re.search(r"[/:]|^(origin|upstream)$", words[0]) else SEND_PACK_IF_RUN
    if sub == "subtree":
        words = positionals(rest, {"-P", "--prefix", "-m", "--message", "-b", "--branch", "--onto", "--annotate"})
        if words[:1] != ["push"]:
            return None
        rest = words[1:]
    elif sub != "push":
        return None
    if fed:
        return "this session may not push refs that xargs or parallel supply."
    for a in rest:
        if long_option(a, ("tags", "follow-tags", "mirror", "all", "branches")):
            return "this session may not push tags, all branches or a mirror."
        if a == "tag":
            return "this session may not push a tag."
        if SPREAD.search(a):
            return "this session may not push with a brace group; write the words out."
    refs = positionals(rest, {"-o", "--push-option", "--repo", "--receive-pack", "--exec"})
    main = False
    for k, ref in enumerate(refs):
        if k == 0:
            if unreadable(ref):
                return "this session may not push to a remote named by a variable or a substitution."
            # The remote; a ref in its place is judged too.
            main = is_main(ref.split(":")[-1].strip())
            continue
        parts = ref.split(":")
        if any(bad_ref(part) for part in parts):
            return "this session may not push a tag, a release line, a pattern or a ref it can't read."
        # `:` alone is every branch that both sides have.
        if not any(part.lstrip("+") for part in parts):
            return "this session may not push a ref with neither side named."
        main = main or is_main(parts[-1].strip())
    if main:
        return ("merge", "this session may not push to main.")
    return None


# gh's flags that take a value, per command, as gh 2.89 has them: the short
# ones as one string. BOOLS are the short ones that take none.
GH_VALUES = {
    "api": ("XfFHqtpR", {"repo", "method", "field", "raw-field", "input", "header", "jq", "template", "hostname",
                        "cache", "preview"}),
    "comment": ("bFR", {"body", "body-file", "repo"}),
    "close": ("crR", {"comment", "reason", "duplicate-of", "repo"}),
    "workflow": ("rfFR", {"ref", "field", "raw-field", "repo"}),
    "secret": ("abeforvR", {"app", "body", "env", "env-file", "org", "repos", "visibility", "repo"}),
}
GH_BOOLS = {"api": "ih", "comment": "ewh", "close": "dh", "workflow": "h", "secret": "uh"}
UNKNOWN_GROUP = "this session may not use a group of gh flags the guard doesn't know; write each flag on its own."


def gh_split(args, greedy):
    """(subcommand, the other words). gh takes flags before the subcommand
    too: there a flag it doesn't know takes the next word (`greedy`). Both
    readings are checked, since gh's own flags there don't."""
    i = 0
    while i < len(args):
        a = args[i]
        if not a.startswith("-"):
            return a, args[:i] + args[i + 1:]
        takes = a in ("-R", "--repo", "--hostname") or (
            greedy and "=" not in a and (a.startswith("--") and len(a) > 2 or len(a) == 2 and a != "--"))
        i += 2 if takes and a not in ("-h", "--help", "--version") else 1
    return "", args


def gh_flags(args, kind):
    """(flags, positionals) as gh reads them, each flag (name, value) with
    its dashes, or None for a group it doesn't know that holds X, f or F.
    Short flags may be written together, and the first that takes a value
    takes the rest of the word (less one `=`), or else the next word."""
    (shorts, longs), bools = GH_VALUES[kind], GH_BOOLS[kind]
    flags, pos, i = [], [], 0
    while i < len(args):
        a = args[i]
        i += 1
        if a == "--":
            pos += args[i:]
            break
        if a.startswith("--"):
            name, eq, value = a[2:].partition("=")
            if not eq and name in longs:
                value = args[i] if i < len(args) else ""
                i += 1
            flags.append(("--" + name, value))
        elif a.startswith("-") and len(a) > 1:
            group = a[1:]
            while group:
                c, group = group[0], group[1:]
                if c in shorts:
                    if group:
                        value = group[1:] if group.startswith("=") else group
                    else:
                        value = args[i] if i < len(args) else ""
                        i += 1
                    flags.append(("-" + c, value))
                    break
                flags.append(("-" + c, ""))
                if group.startswith("="):
                    break
                if c not in bools:
                    if any(x in c + group for x in "XfF"):
                        return None
                    break
        else:
            pos.append(a)
    return flags, pos


GQL_BAD = re.compile(r"(create|update|delete)refs?\b|release|ruleset|deployment|environment|refs/tags|"
                     r"workflowdispatch|(merge|automerge)pullrequest|enablepullrequestautomerge|"
                     r"mergebranch|createcommitonbranch")
GQL_MERGE = re.compile(r"(merge|automerge)pullrequest|enablepullrequestautomerge|mergebranch|createcommitonbranch")
GQL_COMMENT = re.compile(r"(?:add|updateissue)comment")
ID_PARENTS = {"pulls", "issues", "comments", "runs", "commits", "reviews", "check-runs"}
# The header of an instruction to the cloud operator (infra/operator/message.py):
# only the build runner posts one, and a comment whose body this can't read is
# the runner's too (X-sec-S5-08-09). main() exits 4 for these.
INSTRUCTION = "operator-instruction v1"
COMMENT = "comment"
INSTRUCTION_REFUSAL = (COMMENT, "this session may not post an operator instruction.")
UNREAD_REFUSAL = (COMMENT, "this session may not post a comment whose body the guard can't read.")
NOT_ALONE_REFUSAL = (COMMENT, "this session may not post a comment from a file together with anything else, "
                              "since the guard can't read what the file will hold: run that one `gh` command "
                              "alone, with no other command, pipe or redirect (`--jq` picks from the answer).")


def file_text(name, whole=""):
    """A body file's text, or None when it can't be read (stdin, missing,
    not a regular file, under /dev or /proc). A relative path is read from the
    session's folder (the hook's `cwd`), and only when the command changes no
    folder (`cd`, `pushd`)."""
    if not name or name == "-" or unreadable(name):
        return None
    name = os.path.expanduser(name)
    if not os.path.isabs(name) and re.search(r"(^|[\s;&|(])(cd|pushd)(\s|$)", whole):
        return None
    path = os.path.join(os.environ.get("HOOK_CWD", ""), name)
    real = os.path.realpath(path)
    if not os.path.isfile(real) or real.startswith(("/dev/", "/proc/")):
        return None
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return f.read(1 << 20)
    except OSError:
        return None


def api_path(endpoint):
    """An API endpoint as one spelling: no host, query or fragment, decoded,
    lower case, and no empty, `.` or `..` segments."""
    p = urllib.parse.unquote(re.split(r"[?#]", endpoint, maxsplit=1)[0])
    p = re.sub(r"^[a-z][a-z0-9+.-]*://[^/]*", "", p, flags=re.I)
    out = []
    for seg in p.lower().split("/"):
        if seg in ("", "."):
            continue
        if seg == "..":
            if out:
                out.pop()
            continue
        out.append(seg)
    return "/".join(out)


def heredoc(whole):
    """(text, quoted) of the command's inline heredoc, or None."""
    m = re.search(r"<<-?[ \t]*(['\"]?)(\w+)\1[^\n]*\n(.*?)\n[ \t]*\2[ \t]*(\n|$)", whole, re.S)
    return (m.group(3), bool(m.group(1))) if m else None


def json_body(text):
    """A JSON object's `body`, or None when the text isn't one with a string body."""
    try:
        value = json.loads(text)
    except ValueError:
        return None
    body = value.get("body") if isinstance(value, dict) else None
    return body if isinstance(body, str) else None


def single_quoted(value, whole, flag):
    """Whether `value` was written as one single-quoted word after `flag`
    ("field": a `body=` field; "body": gh's --body, -b, --comment or -c), and
    nowhere else in the command, so the shell passed it on as written."""
    v = re.escape(value)
    if flag == "field":
        quoted = len(re.findall(r"body='" + v + "'", whole)) + len(re.findall(r"'body=" + v + "'", whole))
    else:
        quoted = len(re.findall(r"(--(?:body|comment)(?:=|[ \t]+)|-[bc][ \t]*=?)'" + v + "'", whole))
    # Every copy of the value is that quoted word: one elsewhere doesn't vouch for it.
    return quoted > 0 and quoted == len(re.findall(v, whole))


def attached_heredoc(whole):
    """The text one inline heredoc feeds the gh command on its line, or None
    when the command's stdin can't be read here: no heredoc or more than one,
    a `<` redirect, a heredoc on another command, or an unquoted heredoc with
    an expansion."""
    doc = heredoc(whole)
    if doc is None:
        return None
    text, quoted = doc
    outside = whole.replace(text, "", 1)
    if outside.count("<<") != 1 or re.search(r"(?<!<)<(?!<)", outside):
        return None
    line = outside[:outside.index("<<")].rsplit("\n", 1)[-1]
    if not re.search(r"(^|[\s;&(])(\S*/)?gh[ \t]", line):
        return None
    if not quoted and unreadable(text):
        return None
    return text


def alone(whole):
    """Whether the command is one `gh` call and nothing else: no other
    command, pipe, redirect or substitution. Only then does a body file still
    hold at the call what the guard read in it."""
    text = scan(whole)
    if re.search(r"`|\$\(|\$\{[\s|]", text):
        return False
    try:
        toks = split(text)
    except ValueError:
        return False
    # A newline reads as `;`: those at either end separate nothing.
    while toks and toks[0] == ";":
        toks.pop(0)
    while toks and toks[-1] == ";":
        toks.pop()
    return (bool(toks) and os.path.basename(toks[0]) == "gh"
            and not any(t and set(t) <= set(OPS) for t in toks))


def check_comment(sources, whole):
    """A comment's body, from each of `sources` (("text", value, flag),
    ("file", path) or ("json", path); a path `-` is stdin): an operator
    instruction when it starts with the header (message.parse's rule), and
    refused when the guard can't read it."""
    for kind, value, *flag in sources:
        if kind == "text":
            if unreadable(value) and not single_quoted(value, whole, flag[0]):
                return UNREAD_REFUSAL
            body = value
        else:
            if value in ("", "-"):
                text = attached_heredoc(whole)
                if text is None:
                    return UNREAD_REFUSAL
            else:
                text = file_text(value, whole)
                if text is None:
                    return UNREAD_REFUSAL
                if not alone(whole):
                    return NOT_ALONE_REFUSAL
            body = json_body(text) if kind == "json" else text
            if body is None:
                return UNREAD_REFUSAL
        if body.lstrip().startswith(INSTRUCTION):
            return INSTRUCTION_REFUSAL
    return None


def field_sources(fields, input_src):
    """A REST comment's body sources: its `body` fields and `--input`."""
    out = []
    for f in fields:
        key, eq, value = f.partition("=")
        if eq and key == "body":
            out.append(("file", value[1:]) if value.startswith("@") else ("text", value, "field"))
    if input_src is not None:
        out.append(("json", input_src))
    return out


def graphql_bodies(query):
    """Every literal `body` in a GraphQL query, in either string form, or
    None when one can't be decoded."""
    blocks = re.findall(r'body\s*:\s*"""(.*?)"""', query, re.S)
    rest = re.sub(r'body\s*:\s*""".*?"""', "", query, flags=re.S)
    out = list(blocks)
    for m in re.finditer(r'body\s*:\s*"((?:[^"\\]|\\.)*)"', rest, re.S):
        try:
            out.append(json.loads('"' + m.group(1) + '"'))
        except ValueError:
            return None
    return out


def check_gh(args, whole, fed=False):
    """The refusal for a gh command, read both ways gh_split can; one that
    holds for every session comes first. `fed`: xargs or parallel supplies
    more words, so a write has to name what it writes to."""
    return strictest(check_gh_as(args, whole, greedy, fed) for greedy in (True, False))


def check_gh_as(args, whole, greedy, fed):
    sub, after = gh_split(args, greedy)
    if SPREAD.search(sub) or "$" in sub:
        return NAMELESS
    if sub == "api":
        return check_api(after, whole, fed)
    action, after = gh_split(after, greedy)
    if fed and (not action or (sub == "workflow" and action == "run")):
        return FED
    if SPREAD.search(action) or ("$" in action and sub in (
            "pr", "issue", "release", "workflow", "secret", "variable", "alias")):
        return NAMELESS
    if sub == "alias" and action in ("set", "import"):
        return "this session may not define gh aliases, which the guard can't read."
    if sub == "release":
        if action in ("create", "new", "upload", "edit", "delete", "delete-asset"):
            return "this session may not create or change a release."
        return None
    if sub in ("secret", "variable") and action in ("set", "delete", "remove"):
        read = gh_flags(after, "secret")
        if read is None:
            return UNKNOWN_GROUP
        if any(name in ("-e", "--env") for name, _ in read[0]):
            return "this session may not change an environment's secrets or variables."
        return None
    if sub == "workflow" and action == "run":
        read = gh_flags(after, "workflow")
        if read is None:
            return UNKNOWN_GROUP
        target = (read[1] or [""])[0]
        # A number names a workflow too, and the hook can't tell which.
        if (re.fullmatch(r"(.*/)?release(\.ya?ml)?|\d+", target.lower()) or unreadable(target)
                or SPREAD.search(target)):
            return "this session may not run the release workflow, or one named by a number or a variable."
        return None
    if sub == "pr" and action == "merge":
        return ("merge", "this session may not merge pull requests.")
    if sub in ("pr", "issue") and action in ("comment", "close", "reopen"):
        read = gh_flags(after, "comment" if action == "comment" else "close")
        if read is None:
            return UNREAD_REFUSAL
        if any("$" in p for p in read[1][1:]) or any(re.search(r"\$([@*]|\{([@*]|\w+\[[@*]))", p) for p in read[1]):
            return UNREAD_REFUSAL  # flags in a variable
        sources = []
        for name, value in read[0]:
            if name in ("-e", "--editor"):
                return UNREAD_REFUSAL
            if name in ("-b", "--body", "-c", "--comment"):
                sources.append(("text", value, "body"))
            elif name in ("-F", "--body-file"):
                sources.append(("file", value))
        return check_comment(sources, whole)
    return None


def check_api(rest, whole, fed):
    read = gh_flags(rest, "api")
    if read is None:
        return UNKNOWN_GROUP
    flags, pos = read
    if any(SPREAD.search(p) for p in pos):
        return "this session may not call an API path with a brace group; write it out."
    method, fields, input_src = None, [], None
    for name, value in flags:
        if name in ("-X", "--method"):
            method = value
        elif name in ("-f", "-F", "--field", "--raw-field"):
            fields.append(value)
        elif name == "--input":
            input_src = value
    if any(re.search(r"\$([@*]|\{([@*]|\w+\[[@*]))", p) for p in pos):
        return "this session may not call the API with words from a list; write them out."
    method = (method or ("POST" if fields or input_src is not None else "GET")).upper()
    if not pos:
        return FED if fed and method != "GET" else None
    if len(pos) > 1 and method == "GET" and any("$" in p for p in pos):
        method = "?"  # flags in a variable may make it a write
    # gh takes one path. Of several words any may be it: the strictest counts.
    return strictest(check_path(p, method, fields, input_src, whole) for p in pos)


def strictest(reasons):
    """The refusal that holds for every session, or else for all but the
    runner, or else for a command that can't be named."""
    found = sorted((r for r in reasons if r), key=lambda r: 2 if r in IF_RUN else isinstance(r, tuple))
    return found[0] if found else None


def write_to(branch):
    """The refusal for a write to `branch`; none named means the default one."""
    branch = branch.strip() if isinstance(branch, str) else ""
    if not branch or is_main(branch.lower()):
        return ("merge", "this session may not write to main; name another branch.")
    if unreadable(branch):
        return ("merge", "this session may not write to a branch the guard can't read; write its name out.")
    if bad_ref(branch):
        return "this session may not write to a tag, a release line or a ref it can't read."
    return None


def bodies(value):
    """Every text under a `body` key, however deep, of a tool's input."""
    if isinstance(value, list):
        return [b for v in value for b in bodies(v)]
    if not isinstance(value, dict):
        return []
    return [str(v) for k, v in value.items() if k.lower() == "body"] + [
        b for v in value.values() for b in bodies(v)]


def check_tool(name, args):
    """A tool of a GitHub MCP server that the shell part didn't let through."""
    if name in ("merge_pull_request", "enable_pr_auto_merge"):
        return ("merge", "this session may not merge pull requests.")
    if name in ("push_files", "create_or_update_file", "delete_file", "create_branch"):
        return write_to(args.get("branch"))
    if name in COMMENT_TOOLS:
        if any(b.lstrip().startswith(INSTRUCTION) for b in bodies(args)):
            return INSTRUCTION_REFUSAL
        return None
    return f"this session may not use the GitHub tool {name}, which the guard doesn't know; use `gh api` if the guard allows it there."


COMMENT_TOOLS = {
    "add_issue_comment", "update_issue_comment", "issue_write", "create_issue", "update_issue", "sub_issue_write",
    "add_comment_to_pending_review", "add_pull_request_review_comment", "add_reply_to_pull_request_comment",
    "pull_request_review_write", "create_pull_request_review", "create_and_submit_pull_request_review",
    "create_pending_pull_request_review", "submit_pending_pull_request_review"}


def check_path(endpoint, method, fields, input_src, whole):
    """`gh api` with this path, method, fields and `--input`."""
    path = api_path(endpoint)
    if re.search(r"(^|/)graphql$", path):
        # A body from a file or stdin can't be read here; `-f query=` covers
        # every ordinary use.
        if input_src is not None or any(re.match(r"[^=]*=@", f) for f in fields):
            return "this session may not send a GraphQL request from a file or stdin; pass the query with -f."
        text = " ".join(fields).lower()
        # A request the hook can't read in full is refused: a substitution, or
        # a variable in a mutation or in place of the whole query. A
        # written-out query with GraphQL variables is not.
        unread = any("$(" in f or "`" in f or ("$" in f and ("mutation" in f.lower() or "{" not in f))
                     for f in fields if re.match(r"query=", f))
        if unread:
            return "this session may not send a GraphQL request it can't read in full; pass it with -f, written out."
        mutation = "mutation" in text
        # What no session may do comes before what only the runner may.
        if mutation and GQL_BAD.search(GQL_MERGE.sub("", text)):
            return "this session may not change a ref, release, ruleset, deployment, environment or workflow run."
        if GQL_COMMENT.search(text):
            query = next((f.split("=", 1)[1] for f in fields if f.startswith("query=")), "")
            bodies = graphql_bodies(query)
            if bodies is None or len(bodies) < len(GQL_COMMENT.findall(query.lower())):
                return UNREAD_REFUSAL
            if any(b.lstrip().startswith(INSTRUCTION) for b in bodies):
                return INSTRUCTION_REFUSAL
        if mutation and GQL_MERGE.search(text):
            return ("merge", "this session may not merge pull requests or write to main.")
        return None
    if method == "GET":
        return None
    # A variable is read as an id only right after pulls, issues and the like
    # ("repos/o/r/pulls/$PR/merge"); anywhere else in a write path it's refused.
    segments = path.split("/")
    for k, seg in enumerate(segments):
        if seg == "{}" and k > 0 and segments[k - 1] in ID_PARENTS:
            segments[k] = "0"  # an id that `xargs -I{}` fills in
        elif unreadable(seg):
            if (k > 0 and segments[k - 1] in ID_PARENTS
                    and re.fullmatch(r"\$(\w+|\{\w+\})", seg)):
                segments[k] = "0"
            else:
                return "this session may not write to an API path named by a variable or a substitution."
        # gh fills in {owner} and {repo}; {branch} could be any branch.
        elif seg not in ("{owner}", "{repo}") and (any(c in seg for c in "{}[") or seg == ":branch"):
            return "this session may not write to an API path with a brace group or a pattern."
    path = "/".join(segments)
    if (re.search(r"(^|/)(releases|rulesets|environments|pending_deployments)(/|$)", path)
            or re.search(r"^(repos/[^/]+/[^/]+/|repositories/[^/]+/)?(deployments(/|$)|dispatches$)", path)
            or re.search(r"(^|/)git/tags(/|$)", path)
            or re.search(r"(^|/)git/refs/(?!heads/)", path)
            or re.search(r"(^|/)actions/workflows/(release\.ya?ml|\d+)/dispatches$", path)):
        return "this session may not change a tag, release, ruleset, environment, deployment or workflow run."
    if re.search(r"(^|/)actions/runs/[^/]+/approve$", path):
        return "this session may not approve a workflow run."
    if re.search(r"(^|/)issues/([^/]+/comments|comments/[^/]+)$", path):
        reason = check_comment(field_sources(fields, input_src), whole)
        if reason:
            return reason
    m = re.search(r"(^|/)git/refs/heads/(.+)$", path)
    if m and (bad_ref(m.group(2)) or ":" in m.group(2)):
        return "this session may not change a release line."
    if re.search(r"(^|/)branches/.+/rename$", path):
        names = [f.split("=", 1)[1] for f in fields if f.startswith("new_name=")]
        if input_src is not None or not names or any(bad_ref(n) for n in names):
            return "this session may not name a branch as a release line, or by what the guard can't read."
        if any(is_main(n.lower()) for n in names):
            return ("merge", "this session may not write to main.")
    if (m and is_main(m.group(2))) or re.search(r"(^|/)branches/main(/|$)", path):
        return ("merge", "this session may not write to main.")
    if re.search(r"(^|/)merge-upstream$", path):
        named = [f.split("=", 1)[1] for f in fields if f.startswith("branch=")]
        if not named or input_src is not None or any(b.startswith("@") for b in named):
            return write_to("")
        return strictest(write_to(b) for b in named)
    if re.search(r"(^|/)contents(/|$)", path):
        # No branch means the default one, main. The query counts too.
        query = urllib.parse.parse_qsl(endpoint.partition("?")[2].partition("#")[0], keep_blank_values=True)
        named = [f.split("=", 1)[1] for f in fields if f.startswith("branch=")]
        every = named + [v for k, v in query if k.lower() in ("branch", "ref")]
        if any(bad_ref(b) and not unreadable(b) for b in every):
            return "this session may not write to a release line."
        if (not named or input_src is not None
                or any(not b or is_main(b.lower()) or unreadable(b) or ":" in b or b.startswith("@") for b in every)):
            return ("merge", "this session may not write a file to main; name another branch with `-f branch=<name>`.")
    if re.search(r"(^|/)git/refs$", path):
        refs = [f.split("=", 1)[1] for f in fields if f.startswith("ref=")]
        if input_src is not None or not refs or not all(
                r.startswith("refs/heads/") and not bad_ref(r) and ":" not in r for r in refs):
            return "this session may create only branch refs."
        if any(is_main(r.lower()) for r in refs):
            return ("merge", "this session may not write to main.")
    if re.search(r"(^|/)pulls/[^/]+/(merge|ccr/auto_merge)$", path):
        return ("merge", "this session may not merge pull requests.")
    if re.search(r"(^|/)merges$", path):
        return ("merge", "this session may not merge branches through the API.")
    return None


GITHUB_URL = re.compile(r"(?:api|uploads)\.github\.com(/.*)|^\$\{?\w+\}?(/repos/.*|/graphql.*)", re.I | re.S)
VARIABLE_URL = re.compile(r"^\$\{?\w+\}?(/.*)?$", re.S)
# The flags whose value is the next word, which is no address: short, long.
CURL_VALUES = {"curl": "AbcCdDeEFhHKmoPQrtTuUwxXyYz", "wget": "aABDeiIloOPQRtTUwX"}
CURL_LONG = re.compile(r"--(request|method|header|output|output-document|data|data-raw|data-binary|data-ascii|"
                       r"data-urlencode|json|form|form-string|user|user-agent|referer|referrer|cookie|cookie-jar|"
                       r"write-out|upload-file|max-time|connect-timeout|retry|retry-delay|retry-max-time|cacert|"
                       r"cert|key|config|dump-header|timeout|tries|post-data|post-file|body-data|body-file)$")


def check_curl(name, args, whole):
    """curl or wget writing to GitHub's API, by the same rules as `gh api`;
    its body isn't read."""
    urls, method, data, get, k = [], None, False, False, 0
    while k < len(args):
        a = args[k]
        k += 1
        nxt = args[k] if k < len(args) else ""
        if a.startswith("--"):
            m = re.match(r"--(?:request|method)(?:=(.*))?$", a)
            if m:
                method = m.group(1) or nxt
            data = data or re.match(r"--(data|json|form|upload-file|post-|body-)", a) is not None
            get = get or a == "--get"
            if a.startswith("--url="):
                urls.append(a[len("--url="):])
            k += CURL_LONG.match(a) is not None
        elif re.match(r"-[^-]", a):
            for j, c in enumerate(a[1:], 2):
                if name == "curl":
                    get = get or c == "G"
                    data = data or c in "dFT"
                    if c == "X":
                        method = a[j:] or nxt
                if c in CURL_VALUES[name]:
                    k += j == len(a)
                    break
        else:
            urls.append(a)
    if method is None and data and not get:
        method = "POST"
    if method is None:
        return None
    paths = [m.group(1) or m.group(2) for m in map(GITHUB_URL.search, urls) if m]
    if "api.github.com" in whole.lower():
        # The variable may hold the address up to the repository, or all of it.
        named = [m.group(1) for m in map(VARIABLE_URL.match, urls) if m]
        if None in named and method.upper() != "GET":
            return "this session may not write to an address in a variable when the command names GitHub's API."
        paths += [p for p in named if p]
    return strictest(check_api(["-X", method, "--input", "-", p], whole, False) for p in paths[:50])


# `${x%% *}`: one word, whose pattern only trims and never runs.
TRIM = re.compile(r"\$\{\w+[%#][^{}()'\"`$\\\n;&|<>]*\}")


def main():
    tool = os.environ.get("HOOK_TOOL")
    if tool:
        args = json.loads(sys.stdin.read())
        reason = check_tool(tool, args if isinstance(args, dict) else {})
        if reason:
            print(reason[1] if isinstance(reason, tuple) else reason)
        return 0 if not reason else 2 if isinstance(reason, str) else 4 if reason[0] == COMMENT else 3
    raw = TRIM.sub(lambda m: re.sub(r"\s", "_", m.group()), sys.stdin.read())
    # Continuation lines joined as the shell does; an escaped backslash at a
    # line's end joins nothing.
    whole = re.sub(r"(?<!\\)((?:\\\\)*)\\\n", r"\1", raw)
    if unread(whole):
        print("the guard couldn't read this command: a quote stays open.")
        return 2
    # Read three times: as the shell does, without the heredocs' texts; as a
    # whole; and line by line with nothing removed. So neither an apostrophe
    # in a heredoc nor a quote the reading gets wrong can hide a command (a
    # line shlex can't read is split on spaces and operators).
    cmds = commands(scan(heredocs(whole)[0]), 0, whole) + commands(scan(whole))
    # A comment's last backslash joins nothing, so the lines keep a space there.
    for line in re.sub(r"(?<!\\)((?:\\\\)*)\\\n", r"\1 ", raw).split("\n"):
        cmds += commands(line)
    merge = comment = None
    for cmd in cmds:
        fed = False  # xargs or parallel stands before the word
        for w in cmd:
            if w.startswith("GIT_CONFIG") and re.search(r"push\.followtags|remote\.[^=\s]+\.(push|mirror)|=alias\.", w.lower()):
                print(CONFIG)
                return 2
        for i, w in enumerate(cmd):
            # `X="git push ..."` reads as the word `X=git` and the rest.
            name = os.path.basename(re.sub(r"^\w+=", "", w))
            # A program named by a variable is taken by what it's told to do.
            if "$" in w and cmd.run:
                told = {gh_split(cmd[i + 1:i + 8], greedy)[0] for greedy in (True, False)}
                name = ("git" if "push" in told else
                        "gh" if told & {"api", "pr", "issue", "release", "workflow", "secret", "variable", "alias"} else name)
            # `publish` may stand after options, and `--publish` is the old form.
            if name == "publish_release.py" and any(a in ("publish", "--publish") or unreadable(a) for a in cmd[i + 1:]):
                print("only the release run publishes a release, on the owner's approval.")
                return 2
            if name in ("xargs", "parallel"):
                fed = True
            if name == "git":
                reason = check_git(cmd[i + 1:], fed)
            elif name == "gh":
                reason = check_gh(cmd[i + 1:], whole, fed)
            elif name in ("curl", "wget"):
                reason = check_curl(name, cmd[i + 1:], whole)
            else:
                continue
            if reason in IF_RUN and not cmd.run:
                continue
            if isinstance(reason, tuple) and reason[0] == COMMENT:
                comment = comment or reason[1]
            elif isinstance(reason, tuple):
                merge = merge or reason[1]
            elif reason:
                print(reason)
                return 2
    if merge:
        print(merge)
        return 3
    if comment:
        print(comment)
        return 4
    return 0


sys.exit(main())
PY
)

merge_reason=
comment_reason=
# Far less than the time a hook may take, so a slow reading ends in a refusal.
limit=()
command -v timeout >/dev/null && limit=(timeout 10)
case "$tool" in mcp__*)
  name=${tool##*__}
  case "${tool%__*}" in
    *[Gg][Ii][Tt][Hh][Uu][Bb]*) ;;
    *)
      # Another server's tool: these names are GitHub's; any other counts only if it names a repository.
      case "$name" in
        merge_pull_request | enable_pr_auto_merge | push_files | create_or_update_file) ;;
        *) printf '%s' "$input" | jq -e '.tool_input | has("owner") and has("repo")' >/dev/null 2>&1 || exit 0 ;;
      esac ;;
  esac
  case "$name" in
    # Reads, what a session does with its own pull request, and the sessions' own tools.
    get_* | list_* | search_* | *_read | *_get | *_list | subscribe_pr_activity | unsubscribe_pr_activity) exit 0 ;;
    add_repo | register_repo_root | send_message | create_session) exit 0 ;;
    create_pull_request | update_pull_request | update_pull_request_branch | resolve_review_thread) exit 0 ;;
  esac
  reason=$(printf '%s' "$input" | jq -c '.tool_input // {}' 2>/dev/null |
    HOOK_TOOL="$name" "${limit[@]}" python3 -I -c "$TAG_CHECK" 2>/dev/null)
  case $? in
    0) ;;
    2) refuse_tag "$reason" ;;
    3) merge_reason=$reason ;;
    4) comment_reason=$reason ;;
    *) refuse_tag "the guard couldn't read this call of $name." ;;
  esac ;;
esac
if [ "$tool" = Bash ]; then
  cmd=$(printf '%s' "$input" | jq -r '.tool_input.command // empty' 2>/dev/null)
  hook_cwd=$(printf '%s' "$input" | jq -r '.cwd // empty' 2>/dev/null)
  reason=$(printf '%s' "$cmd" | HOOK_CWD="$hook_cwd" "${limit[@]}" python3 -I -c "$TAG_CHECK" 2>/dev/null)
  case $? in
    0) ;;
    2) refuse_tag "$reason" ;;
    3) merge_reason=$reason ;;
    4) comment_reason=$reason ;;
    *)
      # The reader failed or took too long: refuse whatever names git, gh or
      # curl. Without python3 it can't run at all: refuse what names a push,
      # gh or a guarded setting or path, so reading and committing still work.
      named='gh|push|send-pack'
      command -v python3 >/dev/null && named='git|gh|push|send-pack|curl|wget'
      if printf '%s\n' "$cmd" | grep -Eiq -e "(^|[^[:alnum:]_.-])($named)([^[:alnum:]_-]|\$)" \
           -e "$GUARDED"; then
        refuse_tag "the guard couldn't read this command."
      fi ;;
  esac
fi

[ -f "$HOME/.lodestar-runner" ] && exit 0

refuse() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 Only the build runner merges or writes to main. Push to your own branch, open or update the PR, and tell the runner (send_message to runner_session in state.json on the runner-state branch) that it's ready." >&2
  exit 2
}

refuse_comment() {
  echo "Blocked by .claude/hooks/merge-guard.sh: $1 Only the build runner posts operator instructions. For any other comment, write its body with the Write tool and pass the file: \`gh api … -F body=@<file>\`." >&2
  exit 2
}

# A push without a ref isn't judged here; branch protection on main covers it.
[ -n "$merge_reason" ] && refuse "$merge_reason"
[ -n "$comment_reason" ] && refuse_comment "$comment_reason"
exit 0
