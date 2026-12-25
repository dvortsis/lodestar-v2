# X-va-settings-b decisions

The second half of package VP-6 of the visual audit of 2026-12-22: headings (VA-026), the sources' switch (VA-027) and the Overview's "Changed from default" (VA-028). The runner approved the plan on 2026-12-25.

- **Section headings are 16 px and the parts under them 14 px** on every Settings screen, as on the generated ones. The page headings and the columns' widths belong to X-va-page-frame.
- **A source's switch says "Use this source";** the status beside it says how it's doing. Its accessible name is "Use this source: Nyaa", since a control's name has to contain the words shown on it (WCAG 2.5.3).
- **`SettingValue` gains `is_default`** (runner), worked out by the server, so no copy of the defaults can drift in the web code. Always sent, optional in the schema.
  - **It compares the value, not who set it.** A value saved in the app, or set by `config.toml` or a variable, that equals the default leaves "Changed from default". The setting's own screen still says where it comes from, and its modified marker and "Show changed only" still follow that.
  - **For a field that holds a secret** it says only whether one is set. Nothing is compared.
- **Every row has a name in words.** The audit saw one raw key; 30 settings that only hand-built screens show had none, "mode" and "allow_reindex" among them. `settings/overview/names.ts` names them and their choices. A test fails when the server has a setting without a name, or when a copy differs from the screen's own words.
- **Values are words too:** a time instead of seconds for "until", "Set" for a list of keys, and Mono only for an address or a path.
- **A changed setting is listed under the screen that has it** (runner), and its name links there: Language & region's fields, for one, were under Appearance. A test checks that every link opens a screen with that setting.
  - **Six have no link,** because no Settings screen sets them: `content.torznab_adult`, `content.stremio_adult`, `logging.event_log_errors`, `logging.temporary_verbosity`, `logging.temporary_until`, and `preferences.group_versions`, which Search's own page sets.
- **In the list of screens, a group's heading stays at the top** while its screens scroll (runner), so a list that starts scrolled shows there is more above. A link the focus goes to stays clear of it.
- **A scroll in the same frame in which something loads is the person's too.** Going to a setting stays aligned while the page loads (X-va-settings), and it took such a scroll for the browser following the page. The browser never scrolls further than the place moved, so anything else ends the aligning.
- **Sizes** (runner, §2.26): the Overview's first view 33,759 → 36,493 B, 177 B of it for the links. The heading that stays adds about 38 B to every Settings first view. The limits this exceeded are set to the measured figures and 12 B of room. "Settings find" 9,919 → 9,939 B.
