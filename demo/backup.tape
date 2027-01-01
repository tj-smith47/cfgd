# Whole take plays at 1:1 (make-gif-flat.sh, no ramp) — this tape's claim is
# the backup/tamper/restore loop itself, so nothing in it is worth compressing
# away.
#
# Dwell rule, applied to every visible beat below: a hold is 1.5s plus 0.1s per
# line the beat printed, clamped to [2s, 6s]; the one payoff beat (beat 5, the
# restore) gets +1.5s on top; a beat whose output is a single line holds 2s; a
# typed line that prints nothing holds 1s. A reader needs time in proportion to
# what landed on screen, so each Sleep below carries the line count it was
# computed from, measured off a real render of that verb rather than guessed.
# The closing hold reads nothing and stays 2s.
Output "demo/.out/backup/"

Require docker

Set Shell "bash"
# Same font as drift.tape/author.tape — no LazyVim glyphs on screen here, but
# the shell prompt and cfgd's own output (icons, spinners) share the terminal.
Set FontFamily "FiraCode Nerd Font Mono"
Set FontSize 15
Set Width 1320
Set Height 960
Set TypingSpeed 50ms
Set Padding 20
Set Framerate 50

# Everything up to the converged prompt is hidden: this tape's claim is
# declarative backups, not the install that gets a machine to a starting
# point — that is init.tape's job. Recording resumes on an already-converged
# machine, with the nvim module already applied.
Hide
Type "clear"
Enter

Type "docker run --rm -it --hostname jarvispro cfgd-demo:latest bash -l"
Enter
Wait@2m /cfgd\$$/
Sleep 1s

Type "cfgd init --from tj-smith47/cfgd-config --apply-module nvim --theme dracula --yes"
Enter
# Same ceiling as drift.tape's hidden install — see that tape's comment for
# why 60m covers even a worst-case provision.
Wait@60m /cfgd\$$/
Type "source ~/.cfgd.env"
Enter
Wait@30s /cfgd\$$/

# The real tj-smith47/cfgd-config `base` profile also declares two modules
# this container can never converge (jarvis: private repo, no SSH credentials
# baked in; clift: needs charm's apt repo, not present on a bare Ubuntu
# base) — stripped here for the same reason author.tape strips them: both are
# unrelated to this tape's claim (declarative backups), so showing cfgd
# correctly refuse them would just be noise.
# `--yes` also answers the question a config behind this build's schema
# earns on its first interactive command: init leaves a fresh clone as
# committed, and this hidden beat has nobody to ask.
Type "cfgd profile update base --module -jarvis --module -clift --yes"
Enter
Wait@30s /cfgd\$$/

# The cloned config declares no spec.backups — there is no CLI verb to add
# one (cfgd profile update carries no --backup flag), so this is a direct,
# hidden edit of the profile YAML: a small legible data file, then a single
# backups entry naming it. Both edits are setup, never shown. The block is
# APPENDED rather than substituted over a `backups: []` anchor: the cloned
# profile never had one, and the rewrite `profile update` just performed
# prunes every empty section, so there is no line to anchor on. `spec` is
# the document's last key, so a two-space-indented block at EOF is inside it.
Type "printf '%s\n' '# Notes' '' '- Buy milk' '- Pay rent' '- Ship the demo' > ~/notes.md"
Enter
Wait@10s /cfgd\$$/
Type "printf '%s\n' '  backups:' '  - name: notes' '    source: ~/notes.md' '    retention: 5' >> ~/.config/cfgd/profiles/base.yaml"
Enter
Wait@10s /cfgd\$$/
Type "clear"
Enter
Sleep 500ms
Show
Sleep 1s

# Beat 1: the declaration. cfgd backup list reads the recorded runs, so a
# never-run backup shows its source/retention with "never" in Last Run.
Type "cfgd backup list"
Enter
Wait@10s /cfgd\$$/
# 4 lines → 2s
Sleep 2s

# Beat 2: take the snapshot. The output names the stamped snapshot it wrote.
Type "cfgd backup run"
Enter
Wait@10s /cfgd\$$/
# 10 lines → 2.5s
Sleep 2500ms

# Beat 3: tamper from outside cfgd, then show the damage. Combined into one
# line — echo prints nothing itself, so the visible output is entirely cat's.
Type "echo 'oops' > ~/notes.md && cat ~/notes.md"
Enter
Wait@10s /cfgd\$$/
# 1 line → 2s
Sleep 2s

# Beat 4: the snapshot inventory — what restore can put back.
Type "cfgd backup list notes --snapshots"
Enter
Wait@10s /cfgd\$$/
# 4 lines → 2s
Sleep 2s

# Beat 5: the payoff. --yes skips the confirmation prompt for a clean,
# deterministic recording (the CLI reference's own examples restore this
# way); cat proves the original content is back.
Type "cfgd backup restore notes --yes && cat ~/notes.md"
Enter
Wait@10s /cfgd\$$/
# 17 lines → 3.2s, +1.5s as this tape's payoff beat
Sleep 4700ms

# Beat 5b: the restore is itself reversible. The pre-restore safety copy is a
# sidecar beside the source, and rollback puts it back through the same
# lock, hooks and confirmation; cat proves the "oops" edit is on disk again.
Type "cfgd backup rollback notes --yes && cat ~/notes.md"
Enter
Wait@10s /cfgd\$$/
# 15 lines → 3.0s
Sleep 3s

# Beat 6: close the loop on the ledger — the unit counts exactly the snapshot
# it took (the restore's safety copy is a sidecar beside the source, never a
# snapshot), Status fills now that a run has happened, and Last Run is the
# run's own age.
Type "cfgd backup list"
Enter
Wait@10s /cfgd\$$/
# 4 lines → 2s
Sleep 2s

# Closing hold — the last beat's own hold already covers reading it; this is
# only the breath before the loop snaps back.
Sleep 2s
