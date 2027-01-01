# X-walk-user decisions

**The cold walk's fresh session runs as the user that testerbox's own session is, root or not.** The first walk stopped before its first step: the sheet asked for root, and testerbox's session is an ordinary user with `sudo`.

- **The script gives that user the walk's folder and the socket of the walk's Docker** (runner, 2027-01-01). Changing how testerbox's session is started would have been the owner's work, and an ordinary user is closer to a person who follows the guide.
- **The sheet writes the user's number down,** and the script starts nothing without it. So nobody has to name the user in a run entry.
- **The brief tells the fresh session to leave other notes about Lodestar aside,** and to say what they told it that the guide didn't. A subagent on testerbox is given the project's instruction file, which can't be avoided without a new session there.

Refines `2027-01-01-X-walk-sheet.md`; its fence is the same.
