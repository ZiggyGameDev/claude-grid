# Claude Grid

## Always rebuild the pinned app after code changes

The taskbar and Start menu shortcuts launch `target\release\claude-grid.exe` directly, so a source
change only reaches the app the user actually runs once a release build replaces that exe. After
any change to `src/` (unless the user says not to), finish with:

```sh
mv target/release/claude-grid.exe target/release/claude-grid.old.exe 2>/dev/null
cargo build --release
rm -f target/release/claude-grid.old.exe
```

- Windows locks a running exe against overwriting but allows renaming it, so the move lets the
  build succeed while the user's Claude Grid window stays open. Never kill the running instance;
  it holds their live sessions.
- If the build fails, put the old exe back (`mv ...old.exe ...exe`) so the pin still launches.
- A running Claude Grid notices the new exe and restarts into it on its own once every session is idle
  (see `src/update.rs`), so the user needn't reopen it. Only an instance older than the self-update
  feature needs one manual close and reopen from the pin.
- Don't leave `claude-grid.prev*.exe` / `.old.exe` copies piling up in `target\release`.
