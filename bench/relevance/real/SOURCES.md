# Sources of the real-name relevance set

Every torrent name in `corpus.txt` is the name of a real, openly licensed
work, written the way its publisher names its downloads. Nothing here comes
from a crawl, a soak, a pilot or an import: no name or info hash from the
owner's data is in this folder (plan `docs/plan/2026-11-06-m8-hardening.md`,
OQ2).

The rules:
- **Only works whose licence allows redistribution:** free software,
  Creative Commons works, and works in the public domain.
- **No adult content, no copyrighted release names, no scene or pirate
  release names.** A public-domain film appears under the name an archive
  publishes it with, never as a rip of a modern restoration.
- **Names are written in each publisher's own style** (file names, archive
  item names, catalogue titles). Version numbers and dates are real releases
  as of late 2024; a given mirror may spell a detail differently.
- **Info hashes are not committed.** The bin derives each torrent's hash from
  its corpus line, as it does for the synthetic set.
- Project names below are their owners' trademarks, used only to name their
  own releases.

| Family | Works | Publisher | Licence |
|---|---|---|---|
| Linux distributions | Debian 11 and 12 (netinst, DVD, live) | Debian Project | DFSG free software (GPL and others); Debian publishes official torrents |
| | Ubuntu 22.04, 24.04, 24.10; Kubuntu; Xubuntu | Canonical and the Ubuntu flavours | GPL and other free licences; official torrents |
| | Fedora 40 and 41 (Workstation, KDE, Server) | Fedora Project | GPL and other free licences; official torrents |
| | Arch Linux | Arch Linux | GPL and other free licences; official torrent |
| | Linux Mint 21.3 and 22, LMDE 6 | Linux Mint | GPL and other free licences; official torrents |
| | openSUSE Tumbleweed, Leap 15.6 | openSUSE Project | GPL and other free licences |
| | Rocky Linux 9.5, AlmaLinux 9.5 | Rocky Enterprise Software Foundation, AlmaLinux OS Foundation | GPL and other free licences; official torrents |
| | Alpine Linux 3.20 | Alpine Linux | GPL and other free licences |
| | Kali Linux 2024.3 | OffSec | GPL and other free licences; official torrents |
| | Tails 6.9 | Tails | GPL-3.0 and other free licences |
| BSD systems | FreeBSD 13.4 and 14.1 | FreeBSD Project | BSD-2-Clause and other free licences |
| | NetBSD 10.0 | The NetBSD Foundation | BSD-2-Clause |
| Free software | Blender 4.2 | Blender Foundation | GPL-3.0-or-later |
| | LibreOffice 24.8 | The Document Foundation | MPL-2.0 |
| | GIMP 2.10 | GIMP team | GPL-3.0-or-later |
| | VLC 3.0 | VideoLAN | GPL-2.0-or-later |
| | Krita 5.2 | KDE / Krita Foundation | GPL-3.0-or-later |
| Open movies | Elephants Dream (2006) | Blender Foundation | CC BY 2.5 |
| | Big Buck Bunny (2008) | Blender Foundation | CC BY 3.0 |
| | Sintel (2010) and its soundtrack | Blender Foundation | CC BY 3.0 |
| | Tears of Steel (2012) | Blender Foundation | CC BY 3.0 |
| | Cosmos Laundromat (2015) | Blender Institute | CC BY 4.0 |
| | Spring (2019), Sprite Fright (2021) | Blender Studio | CC BY 4.0 |
| Public-domain films | A Trip to the Moon (1902), The Great Train Robbery (1903), The Cabinet of Dr. Caligari (1920), Nosferatu (1922), Nanook of the North (1922), The General (1926), Metropolis (1927) | Internet Archive and Wikimedia Commons copies | Public domain in the United States (published before 1931) |
| Public-domain books | Pride and Prejudice, Frankenstein, Moby-Dick, Alice's Adventures in Wonderland, Through the Looking-Glass, The Adventures of Sherlock Holmes, The Hound of the Baskervilles, Dracula, The Time Machine, The War of the Worlds, Twenty Thousand Leagues under the Sea | Project Gutenberg | Public domain (every author died more than 70 years ago) |
| | The Project Gutenberg DVD (April 2010), a disc image of its books | Project Gutenberg | Public domain in the United States (the books on it); Project Gutenberg publishes the image itself |
| Public-domain audiobooks | Pride and Prejudice, Frankenstein, Dracula, The Adventures of Sherlock Holmes | LibriVox | Public domain (LibriVox dedicates its recordings to the public domain) |
| CC0 music | Open Goldberg Variations (2012), The Open Well-Tempered Clavier (2015), played by Kimiko Ishizaka | Open Goldberg project | CC0 1.0 |
| Open data | Wikipedia database dumps (English, German) | Wikimedia Foundation | CC BY-SA 4.0 and GFDL |
| | Wiktionary database dump (English) | Wikimedia Foundation | CC BY-SA 4.0 and GFDL |
| | OpenStreetMap planet file and a regional extract | OpenStreetMap Foundation; Geofabrik | ODbL 1.0 |
