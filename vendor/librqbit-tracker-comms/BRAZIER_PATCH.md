# Brazier patch

This is librqbit-tracker-comms 9.1.0 from crates.io (Apache-2.0, by the rqbit
authors, https://github.com/ikatson/rqbit), used through `[patch.crates-io]`
in the workspace `Cargo.toml`.

One change, in `src/tracker_comms_udp.rs`: `UdpTrackerClient::new` falls back
to an IPv4 socket when it cannot bind `[::]:0`. Upstream binds `[::]:0`
unconditionally, so `librqbit::Session::new_with_opts` failed on hosts with
IPv6 turned off, even with trackers disabled, and Pirate Face could not start.

Drop this directory and the patch entry once upstream has the same fallback.
