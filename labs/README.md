# Window tests

The same small file window built twice, to choose how Lynko draws its interface.

- `native`: Rust with Slint. Draws with the processor by default, or with the graphics card using `--gpu`.
- `tauri`: Rust with a web page shown by WebView2.
- `shared`: folder listing, drives, theme icons and program icons used by both.
- `compare`: opens each one, runs the same steps and prints a table.

Both windows are read only. They never copy, move, rename or delete anything.

## Run

```
cd labs
cargo build --release
target\release\lab-compare
```

`lab-compare idle` leaves the native window still and lists what wakes it up.

To try a window by hand, open `target\release\lab-native` or `target\release\lab-tauri`.

This folder is its own workspace, so building Lynko does not build these tests.
