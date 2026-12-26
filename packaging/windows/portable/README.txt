Lodestar for Windows (portable)
===============================

No installation, no service, no changes to Windows. Everything stays in this
folder, so you can delete it to remove Lodestar.

To start: double-click "Start Lodestar.cmd". Your browser opens the web page
at http://127.0.0.1:8090/. The first-run setup token is printed in the black
window; paste it into the page to create your password.

To stop: press Ctrl+C in that window and wait for shutdown to finish before
closing it. This lets Lodestar save its database and index. Once Lodestar has
stopped, cmd may ask "Terminate batch job (Y/N)?". Answer N and the launcher
prints "Lodestar stopped." before its final prompt; Y closes it at once.

Unpack the zip inside your own user folder (for example Documents), not at the top of a drive
or on a shared drive: other people on this PC could otherwise read your data. Your data is in the
"data" folder next to lodestar.exe. Keep this folder on
a fast local drive (SSD if you can), not on a network share or a synced
folder such as OneDrive.

Lodestar keeps the "data" folder private: at each start it lets only you,
SYSTEM and Administrators open it. If the folder belongs to another account
or holds files that aren't Lodestar's, it leaves the folder as it is and logs
a warning.

Windows may ask whether to allow Lodestar through the firewall the first time.
Tick "Private networks" only and clear "Public networks". Lodestar does not
send data about you anywhere.

The web page answers on this PC only. To open it from another trusted PC on
your home network, stop Lodestar and open config.toml in the "data" folder
with Notepad. If there is none, make it: set "Save as type" to "All files", or
Notepad saves it as config.toml.txt. Add these two lines, and save:

    [http]
    bind = "0.0.0.0:8090"

If the file has an [http] line already, add only the second line under it.
This means every network this PC is on. Next, look in Windows Security >
Firewall & network protection > Allow an app through firewall: if lodestar is
in the list, clear Public there. Then start Lodestar again. When Windows asks
about the firewall, tick "Private networks" only.
To go back to this PC only, remove the bind line and start Lodestar again.
Never forward port 8090 on your router.

This build is not code-signed yet, so Windows SmartScreen may say "Windows
protected your PC". Check the download against the .sha256 file on the
release page, then choose "More info" > "Run anyway".

Want it to start with Windows, with firewall rules set up for you? Use the
installer (the .msi) instead.

More help: https://github.com/dvortsis/lodestar-v2/blob/main/packaging/windows/README.md
Licence: GNU AGPL-3.0-or-later (see LICENSE).
