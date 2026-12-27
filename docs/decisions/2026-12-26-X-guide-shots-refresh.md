# X-guide-shots-refresh decisions (#1822)

- **The command box in Add a worker is as tall as its command,** up to half the window (`--notice-max-height`, as the companions' template boxes are). It was four rows, which cut off the last line of the Docker command and most of the Compose file. Above the limit it scrolls. A browser that can't size a field to its text (`field-sizing`) keeps the four lines it had, and scrolls. The rule is set on the field itself, not by a utility class, so it adds nothing to the first load.
- **Only this box changes.** The shared text field stays as it is: its other uses are for typing in, or hold lists of any length.
- **The docs captures run on port 8090,** Lodestar's own, not the test server's 4173. Settings → Outputs shows the address it was opened at, and readers copy what a picture shows.
- **Browser tests wait for a part before they read or use it.** One failed in CI because it measured a part that hadn't loaded, and holding every part back showed twelve more. `openPaletteWithKey` presses the key once: the shell keeps it from the moment it mounts, and a second press closed the palette again.
