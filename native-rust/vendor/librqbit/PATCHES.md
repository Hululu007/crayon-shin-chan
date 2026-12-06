# Local librqbit patches

Source: crates.io `librqbit` 8.1.1, upstream commit
`00b97485160ff5b5aa2b379ea0815d568ec665f0`, `crates/librqbit` in
https://github.com/ikatson/rqbit. The upstream Apache-2.0 notice is in `LICENSE`.
The complete license is in `LICENSE-APACHE`.

The application enables only `default-tls` and `disable-upload`. Windows uses
the operating system's SChannel and CryptoAPI; no external torrent process is
started. Other operating systems have not been validated for this build.

- `peer_info_reader/mod.rs`: reject zero metadata and cap BEP9 metadata at
  2 MiB before allocating the receive buffer. Reject unsolicited or late data
  without panicking, and require a consistent advertised total size.
- `dht_utils.rs`: at most four concurrent metadata connections, 256 distinct
  candidate peers, and a bounded pending queue. Initial peers are deduplicated.
- `Cargo.toml`: disable the upstream build script and omit examples that are
  not shipped here. The npm/Web UI sources and build script are not vendored;
  the application's business interface remains in Rust/Dioxus. An independent
  workspace table permits running the vendored library's security regressions.
- `torrent_state/live/mod.rs`: explicitly name the borrowed lock-guard
  lifetimes to satisfy Rust 1.90's lifetime syntax lint without suppressions.

The application supplies its own bounded storage rather than the upstream
Windows positioned-I/O implementation. A torrent link or metadata response
alone is not a verified media decode.
