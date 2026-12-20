# Setup: vnest-mcp

Set this up for me. This is a Rust MCP server that drives the Android guests of the Virtual Nest app
on my phone. Do the following from the directory this file is in.

## 1. Prerequisites

- The Virtual Nest app on the phone, with at least one guest.
- `adb` on the `PATH`, and the phone plugged in or paired for wireless debugging. Without
  adb, see "Over Wi-Fi" below.
- Rust, only to build it yourself. The
  [latest release](https://github.com/Servus-Altissimi/vnest-mcp/releases/latest) has
  binaries.

## 2. Install

```sh
cargo install --path . --locked
```

This puts `vnest-mcp` in `~/.cargo/bin`.

## 3. Register

Add it to the config of the MCP client I use, as a server started with a command:

```json
"vnest": {
  "command": "/home/me/.cargo/bin/vnest-mcp"
}
```

Back up the config first and leave the other servers as they are. Use full paths.

With more than one device on adb, set `ANDROID_SERIAL` to the phone's serial from
`adb devices`. Ask me which one if it is not clear.


## 4. Verify

Restart the client and call `status`, then `guests`.

## Over Wi-Fi

Ask me to turn on "Direct API for computers" and "Also over Wi-Fi" in the app's Settings
and to save the pairing code it shows in a file. Set `VNEST_PAIR_FILE` to that file. The
code gives full control of the guests, so do not print it.
