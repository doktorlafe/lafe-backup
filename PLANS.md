# Plans

## Next update: Telegram notifications

Report every `lafe-backup run` (including the nightly timer) to a Telegram chat:
`✅ backup OK` with the summary line, or `❌ backup FAILED` with the error.

- `lafe-backup telegram <chat_id> <token_file>`, `telegram test`, `telegram off`
- `lafe-backup notify always|failure` – every run, or failures only
- The bot token lives in its own file (chmod 600), never in the config, which
  anyone may read; warn when the file is readable by others.
- Send with `curl`, passing the token on stdin so it stays out of the process
  list; never print the token in errors.
- A message that cannot be sent is a warning; it must not fail the backup.

A working implementation already exists in commit `5e51752` (reverted in the
next commit until it is tested with a real bot). Restore it with
`git revert 257d072` or cherry-pick it, then test with a real bot and
chat before releasing.

Still open for that update:
- a Telegram row in the terminal menu
- reporting backups started from the menu
