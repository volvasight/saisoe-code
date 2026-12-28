# Bundled third-party skills

The skills under this directory are bundled with SaIsoE Code as built-in
skills. They are seeded into `~/.saisoe/skills` on daemon start and spread
to supported engines like any installed skill. Users can disable or delete
them in Settings → Skills; those choices survive updates (a "Restore
bundled skills" button brings deleted ones back).

| Bundle | Source | Commit | Licence |
|---|---|---|---|
| `ponytail/` (7 skills) | https://github.com/DietrichGebert/ponytail | `c018488` | MIT (see `ponytail/LICENSE`) |
| `caveman/` (22 skills) | https://github.com/JuliusBrussee/caveman | `95227c7` | Apache-2.0 / MIT (see `caveman/LICENSE`, `caveman/LICENSE-MIT`) |

Only the `skills/<name>/` folders containing a `SKILL.md` are vendored,
unmodified. Skill scripts are data only; SaIsoE Code never executes them.
