# vnest-mcp

Virtual Nest's API as an MCP server, so an agent on a computer can drive the
Android guests running in the Virtual Nest app on a phone: start and stop them,
run shell commands as their root, take screenshots, read the view tree, tap and
type, install apps, set the identity, proxy and VPN, and read logcat and the
network log.

## Install

Download the binary for your computer from the
[latest release](https://github.com/Servus-Altissimi/vnest-mcp/releases/latest),
make it executable and add it to your agent. For Claude Code:

```sh
chmod +x vnest-mcp-*
claude mcp add --scope user vnest -- /path/to/vnest-mcp
```

Or build it yourself with Rust:

```sh
cargo install --git https://github.com/Servus-Altissimi/vnest-mcp --locked
```

## Reaching the phone

- **Over adb** (the default): plug the phone in or pair wireless debugging.
  `adb` has to be on the `PATH`; with more than one device, set
  `ANDROID_SERIAL`. The server sets up the forward to the app itself.
- **Over Wi-Fi**: turn on "Direct API for computers" and "Also over Wi-Fi" in
  the app's Settings, then set `VNEST_PAIR` to the pairing code it shows, or
  `VNEST_PAIR_FILE` to a file holding it.

Screenshots go to `VNEST_SHOTS`, by default `<temp>/vnest-shots`.

## Tools

`status`, `guests`, `guest`, `shell`, `screenshot`, `views`, `input`,
`clipboard`, `macros`, `permissions`, `props`, `identity`, `proxy`, `vpn`,
`network`, `install`, `apps`, `logcat` and `files`. Each takes `guest`, an id
or a name; without it, the first guest.
