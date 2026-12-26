# X-flake-insights-table-toggle decisions

- **The test changes, not the app** (runner's question). No focus is lost. The Fetch link moves the focus to the funnel's heading at once, while the panel under it is a chunk of its own (§10.1) that can still be loading. A Tab pressed in that moment runs past the panel's place, and the next way there is once round the page: 39 stops usually, 91 when the segments below were drawn first. The limit is 50.
- **The test now waits for the strip and for the panel,** as a person who looks at the page does, and then holds that "View as table" is the very next stop after the heading.
