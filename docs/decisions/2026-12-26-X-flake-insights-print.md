# X-flake-insights-print decisions

- **The failure:** once in CI, the printed Insights report took two pages on US Letter at 1024 px. A4, printed just before, took one.
- **It's a fault in the page, not in the test.** On Letter the report had 11 px of room, less than a line of text, and only because the test printed without margins. With the 1 cm that a browser adds, it needed 63 px more than there was: two pages every time. On A4 it had 4 px left.
- **What tipped it over, most likely:** a print without the web font. The face shown instead needs 45 to 48 px more, which gives exactly CI's result: one page on A4, two on Letter. A font that came late, a slow processor and prints straight after each other didn't bring it about here, except once in 648 prints under load. How CI came to print without its font isn't known.
- **The report is arranged as on a wide screen now:** the five figures in one row, and "Needs attention" beside the chart. The sheet is narrower than the breakpoint, but the report is printed at 65 %, so it has the width. The text keeps its size. The wide screen's own rules now apply to print too, so there's no second copy of them.
- **Room on Letter with a browser's margins:** 129 px, and 82 px without the web font.
- **The test prints with a browser's margins,** and also without the web font, with one more thing to attend to, and with none.
