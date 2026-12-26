# Appendix A: Answers to check your understanding

Answers to the questions at the end of each chapter, in the same order.

## Chapter 1: Before you start

1. No. It fetches only each torrent's description, so no content lands on your disk.
2. The index does random reads and writes, which spinning disks and network shares handle slowly.
3. No. Lodestar works without a router change, and forwarding is optional.

## Chapter 2: Install on Unraid and Docker

1. Use `/mnt/cache/appdata/lodestar` or your pool's path. `/mnt/user` goes through Unraid's FUSE layer, which is slow and risky for SQLite.
2. A **PUID** only Lodestar uses, such as `1500`, so its data folder stays private to it, and **PGID** `100`, so shared folders keep working. `99` and `100` also work. Never use `0`: that is root. Lodestar makes **Data** belong to the user you choose on start.
3. Once the admin password exists. After that no token is printed or needed.

## Chapter 3: Keep Lodestar safe

1. Set up a VPN such as WireGuard or Tailscale and connect through it. Don't forward port `8090` or use the router's DMZ.
2. It gives better reach, and it opens that port to the internet. It doesn't change who sees your IP address: without a VPN, DHT peers see it either way.
3. The backup holds `seal.key` and `auth.json`, so a public share would expose secrets. A restore also brings back the password, API keys and sign-ins from the time of the backup. A sign-in lasts 30 days, so an old one can still work. After a restore, open **Settings**, then **Security**. Select **Sign out other sessions…**, or change the password: both end every other sign-in. If you changed the password since the backup, change it again, because the restore brought the old one back. Then replace your API keys.

## Chapter 4: Install on Windows and Linux

1. So the program and the scripts Windows runs as SYSTEM stay out of other users' reach. It always goes in `C:\Program Files\Lodestar`.
2. Your data in `C:\ProgramData\Lodestar`: library, password and keys. To remove it too, run `msiexec /x <the MSI you installed> REMOVE_DATA=1` from an elevated PowerShell, after a backup.
3. To a pool path such as `/mnt/cache/appdata/lodestar`. `/mnt/user` goes through Unraid's FUSE layer, which is slow for the index and risky for the database.
4. Open **Settings → Crawler**, set **Crawl intensity** one step lower, then restart Lodestar with `Restart-Service Lodestar`, `sudo systemctl restart lodestar`, or by starting the portable ZIP again. The change applies at the next start.

## Chapter 7: Connect other apps

1. So you can revoke or regenerate one app's key without breaking the others, and a leaked key reaches only one app.
2. In Sonarr, open the Lodestar indexer and add category `5045` to **Categories**, and `5000` too. Through Prowlarr, Sonarr gets both by itself.
3. Regenerating stops the old key at once, and Prowlarr still has it. Paste the new key into **API Key** in Prowlarr and test again.
4. Delete it and select **Download export** again. A failed export ends partway, and nothing inside the file says so.

## Chapter 8: Add companions

1. Starting a container needs the Docker socket, which gives control of every container on the host, the same as root. Lodestar shows the file and you apply it.
2. No. Never forward a companion's web page port. Reach it over a VPN instead.
3. qBittorrent, because Lodestar sets it up most fully. You confirm each install so that nothing is downloaded, and nothing runs, unless you've seen it and its SHA-256 matches.
4. Choose qBittorrent under **Companion** in **Companions you already run**, type its **Address**, such as `http://192.168.1.20:8080`, and select **Add**.

## Chapter 9: Add workers

1. Not much. Workers on one router share its public address and connection table, so they add processing power but not reach. A worker on a different network, such as another internet connection or VPN exit, helps more.
2. Open to the internet, the port lets anyone try to join your cluster. Use a private overlay such as Tailscale or WireGuard, or your home network.
3. The right to join as one named worker. It works once, lasts 15 minutes and is shown once.
4. For **Offline**, check that the worker is running and can reach the cluster port. It crawls nothing meanwhile. For **Clock off**, turn on automatic time (NTP) on the worker.
5. They go to your other workers. No: a revoked worker leaves the list. To delete what it stored, use **Purge data from this worker**, which revokes it too.

<!-- nav:start -->
---

[← Chapter 9: Add workers](09-add-workers.md) · [Contents](README.md#contents) · [Appendix B: Settings reference →](appendix-b-settings-reference.md)
<!-- nav:end -->
