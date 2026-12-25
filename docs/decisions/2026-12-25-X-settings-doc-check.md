# X-settings-doc-check decisions

- **CI holds the guide's settings reference to the settings Lodestar has.** `.github/scripts/settings_doc.py` compares each row of appendix B that names a setting with the server's own list: the label, the variable, the `config.toml` key, the default, the range and "Applies after restart". M8-DOC-3b-1 made the page right by hand (§2.14); this keeps it so.
- **Every other setting is on a list with a reason.** A new setting fails the check until it has a row, or a line under `LEFT_OUT` saying why the page doesn't need it. A row for a setting that is gone fails too.
- **It reads golden files, not a build.** `settings_index.txt` was there already. `setting_defaults.txt` is new and holds every default; a Rust test fails when it is out of date. So the check needs no compiler and runs in seconds.
- **It runs on every pull request,** in ci.yml's `changes` job, not behind a filter. The page, the settings and the screens' labels each change in different pull requests, and any of them can make the page wrong.
- **Two defaults aren't in the file:** `general.data_dir` and `logging.file_folder`. They depend on the platform.
- **Left to people:** the recommended value, the prose, the template tables and the values a variable takes. `packaging/unraid/test_validate.py` checks the templates themselves.
