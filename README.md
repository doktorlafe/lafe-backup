# lafe-backup

<p align="center">
  <a href="https://backuplin.laferrari.eu"><img src="docs/hero.png" alt="lafe-backup – packs the folders you choose into one archive on a network drive, every night" width="100%"></a>
</p>

<p align="center">
  <a href="https://backuplin.laferrari.eu"><img alt="Website" src="https://img.shields.io/badge/website-backuplin.laferrari.eu-F0C02F?style=for-the-badge&labelColor=13303A"></a>
  <a href="https://www.rust-lang.org"><img alt="Written in Rust" src="https://img.shields.io/badge/Rust-written_in-E8ECE4?style=for-the-badge&logo=rust&logoColor=13303A&labelColor=E8ECE4&color=13303A"></a>
  <img alt="Platform: Linux" src="https://img.shields.io/badge/platform-Linux-13303A?style=for-the-badge&logo=linux&logoColor=white">
  <img alt="Scheduled by systemd" src="https://img.shields.io/badge/scheduled_by-systemd-13303A?style=for-the-badge">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-13303A?style=for-the-badge"></a>
  <a href="https://github.com/doktorlafe/lafe-backup/commits/main"><img alt="Last commit" src="https://img.shields.io/github/last-commit/doktorlafe/lafe-backup?style=for-the-badge&color=13303A"></a>
</p>

A small backup tool written in Rust. It packs the selected folders and files
into a single timestamped `.tar.gz` archive in a destination folder (typically
on a mounted network drive) and prunes old archives as it goes.

- configured through an interactive terminal UI or through commands
- the archive preserves permissions, owners and symlinks (symlinks are not followed)
- if the destination lives on a mounted drive that is not currently mounted, the
  backup fails and writes nothing to the local disk
- the archive is written as `.partial` and renamed only after it completes successfully

The interface and messages are in English. Czech is available too: set
`LAFE_BACKUP_LANG=cs` (a Czech locale such as `LANG=cs_CZ.UTF-8` works as well).

## Installation

Requires [Rust](https://rustup.rs) and a C linker (`gcc`). On Debian/Ubuntu:

```sh
sudo apt update
sudo apt install -y build-essential                              # gcc and the C linker
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # Rust
```

Then clone and install:

```sh
git clone https://github.com/doktorlafe/lafe-backup
cd lafe-backup
sh install.sh
```

The script builds a release binary (in `~/.cache/lafe-backup-target`, so it also
works from a network drive without execute permission) and installs it to
`~/.local/bin/lafe-backup`. Updates are installed the same way.

## Usage

Run it without arguments to open the interactive menu:

```sh
lafe-backup
```

<p align="center"><img src="docs/tui.png" alt="The lafe-backup terminal menu: destination, archive name, retention, schedule, folders to back up, excluded names and actions" width="100%"></p>

<sub>The terminal menu with an example setup.</sub>

| Key | Action |
| --- | --- |
| `↑` `↓` / `j` `k` | move |
| `Enter` | edit the row, open the folder browser |
| `Space` | in the browser, add/remove a source or pick the destination |
| `←` `→` | in the browser, go up a level / into a folder |
| `.` | show hidden files |
| `e` | type a path by hand |
| `d` | remove a source or an excluded name |
| `r` | run a backup |
| `q` | quit |

Settings are stored in `~/.config/lafe-backup/config`, or in
`/etc/lafe-backup/config` once that exists (set the `LAFE_BACKUP_CONFIG`
variable to use a different path).

## Automatic backups

The frequency is set on the “Schedule” row of the interactive UI –
`Enter` on it opens a picker (every 30 seconds, every 1–30 minutes, hourly, every 2–12 hours,
daily, weekly, off),
where `←` `→` change the hour and `Tab` the day of the week – or with the
`schedule` command, which generates and enables a systemd user timer
(`~/.config/systemd/user/lafe-backup-archiv.{service,timer}`):

```sh
lafe-backup schedule daily 03:00   # every day at 03:00
lafe-backup schedule 6h            # every 6 hours
lafe-backup schedule 5m            # every 5 minutes
lafe-backup schedule 30s           # every 30 seconds
lafe-backup schedule hourly        # every hour
lafe-backup schedule Mon 02:30     # every Monday at 02:30
lafe-backup schedule off           # turn automatic backups off
sudo loginctl enable-linger "$USER"   # once: so the timer runs even when you are not logged in
```

Any other systemd `OnCalendar` expression works too (`man systemd.time`). With
more frequent backups, remember to raise `keep` – it counts archives, not days.

## Telegram notifications

`lafe-backup run` can report every backup to a Telegram chat:

```
✅ lafe-backup on myserver: backup OK
done: /mnt/storage/backups/backup-homeserver-20261206-030512.tar.gz (55747 items, 1.4 GiB -> 374.8 MiB, 0 skipped)
```

or, when something goes wrong, `❌ … backup FAILED` with the error.

1. Create a bot with [@BotFather](https://t.me/BotFather) and send it any message.
2. Put the bot token in a file only you (or root) can read, as `TG_TOKEN=<token>`
   or just the token itself:
   ```sh
   sudo install -m600 /dev/null /etc/lafe-backup/telegram.env
   sudo nano /etc/lafe-backup/telegram.env
   ```
3. Find your chat ID (`https://api.telegram.org/bot<token>/getUpdates` lists it
   after step 1) and turn notifications on:
   ```sh
   sudo lafe-backup telegram <chat_id> /etc/lafe-backup/telegram.env
   sudo lafe-backup telegram test     # sends a test message
   lafe-backup notify failure         # optional: report failures only
   ```

The token never goes into the config (which anyone may read) and is passed to
`curl` on stdin, so it does not show up in the process list. A message that
cannot be sent prints a warning but never fails the backup itself. Dry runs and
backups started from the menu are not reported.

## Backing up system folders

Folders only root can read (`/etc`, parts of `/opt`, …) are skipped with a
warning when the backup runs as a normal user. To include them, install a
root-owned copy that `sudo` can find and schedule the backup through `sudo`:

```sh
sh install.sh --system             # also installs a root-owned copy to /usr/local/bin
sudo lafe-backup schedule hourly   # system timer, backups run as root
```

`sudo lafe-backup` uses the same settings as `lafe-backup` (the config of the
user who called `sudo`). Scheduling through `sudo` replaces the user timer with
a system one in `/etc/systemd/system`; from then on the frequency is changed
with `sudo` too. Such archives contain everything root can read, so keep the
destination private.

The root timer runs `/usr/local/bin/lafe-backup`, which only root can modify;
`schedule` refuses to set up a root timer for a binary a normal user could
replace. After every update run `sh install.sh --system` again, otherwise the
timer keeps running the old version.

Scheduling through `sudo` also copies the settings to `/etc/lafe-backup/config`
(owned by root). From then on that file is used by everyone, and changes need
`sudo` (`sudo lafe-backup add …`), so a normal user cannot make root archive
arbitrary files or write them elsewhere.

## Restoring

The archive holds absolute paths without the leading slash, so it unpacks with
plain `tar`:

```sh
tar -xzf lafe-arm-20261010-225854.tar.gz -C /target/folder
```

## Commands

Everything in the menu can also be done from the command line. Run
`lafe-backup --help` for the list:

```
lafe-backup add <path>...        add folders/files to back up
lafe-backup remove <path>...     stop backing them up
lafe-backup dest <folder>        set where archives are stored
lafe-backup exclude <name>...    skip files/folders with this name
lafe-backup unexclude <name>...  stop skipping them
lafe-backup keep <n>             how many recent archives to keep (0 = never delete)
lafe-backup name <name>          archive prefix -> <name>-YYYYMMDD-HHMMSS.tar.gz
lafe-backup schedule <when>      how often to back up (see Automatic backups)
lafe-backup show | list          print the current settings
lafe-backup run [--dry-run]      run a backup (--dry-run only lists what would be backed up)
```

## License

[MIT](LICENSE)
