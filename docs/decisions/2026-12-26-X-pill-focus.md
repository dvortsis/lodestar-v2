# X-pill-focus decisions

- **The status pill is one link whatever its state** (runner). A state with an explanation used to draw the link inside a tooltip and one without drew it alone, so each change between the two replaced the element and dropped the keyboard focus on it. The link is now always the tooltip's trigger, and a tooltip without words opens nothing (`Tooltip.svelte`).
- **The real pill takes over the focus of the stand-in** the top bar shows until the status module has loaded. The pill sees, while it's made, that the stand-in has the focus, so `TopBar.svelte` needs no change. Focus anywhere else stays where it is.
- **A change of state never opens an explanation.** It's announced, as before, and opens the next time the pill is reached. One that's open closes when its words go. `Tooltip.svelte` closes it itself, as Bits UI leaves a disabled tooltip open and would show it later, with nobody on the pill.
