# What env file loaders really read

`cases.json` lists small env files and what each loader makes of them. The values are not written
by hand: the `read.*` scripts ask the real libraries. `crates/envsift-core/src/loader.rs` has to
give the same, except for the loaders in `differs`, where we read something else on purpose or
where a rare quirk is not worth its code. A loader that refuses the file is left out.

`files` is ordered by precedence, `.env.local` before `.env`. `shell` is the environment of the
process. No case runs a command: envsift leaves `$(...)` as text.

To add a case or to check a new version of a loader:

```sh
fixtures/loaders/install.sh /tmp/loaders
LOADERS=/tmp/loaders/js node fixtures/loaders/read.mjs fixtures/loaders/cases.json
/tmp/loaders/py/bin/python fixtures/loaders/read.py fixtures/loaders/cases.json
GEM_HOME=/tmp/loaders/gems ruby fixtures/loaders/read.rb fixtures/loaders/cases.json
LOADERS=/tmp/loaders/php php fixtures/loaders/read.php fixtures/loaders/cases.json
/tmp/loaders/go/read fixtures/loaders/cases.json
```

The system test `system_loaders` does the same in CI and shows every value that has changed.
