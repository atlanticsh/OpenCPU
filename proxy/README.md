# OpenCPU Wisp proxy

The network of guests running in the browser. A browser cannot open TCP
or UDP sockets, so the guest's connections travel over one WebSocket to
this proxy, which opens the real ones. The protocol is
[Wisp](https://github.com/MercuryWorkshop/wisp-protocol): frames of a type,
a stream id and a payload, many streams per WebSocket, with flow control.

- Version 2 when the client asks for the `wisp-v2` subprotocol, with the
  UDP and stream open confirmation extensions (a CONTINUE once the TCP
  connection is up, so `connect` fails when the connection is refused,
  as on Linux), plus OpenCPU's extension `0xF0`, half-close: an empty
  DATA frame ends one direction of a stream (`shutdown(SHUT_WR)` in the
  guest, or the far end closing its side). Version 1 otherwise.
- UDP only to port 53: DNS queries are answered over HTTPS (Cloudflare's
  resolver unless `DOH_URL` says otherwise), so the runtime needs no UDP.
- The client side is `WispNet` in `opencpu-user`, used by
  `opencpu-wasm`; the playground opens the WebSocket in its worker.

## Files

- `src/wisp.ts`: the protocol, independent of the runtime.
- `src/worker.ts`: the Cloudflare Worker (`connect()` from
  `cloudflare:sockets`). It only accepts pages from `ALLOWED_ORIGINS` and
  TCP to `TCP_PORTS` (default 80 and 443), never to private, loopback or
  link-local addresses.
- `src/dev.ts`: the same proxy on this machine with Bun and Node's
  sockets, for development: any port, private addresses allowed (so a
  guest reaches this machine at 10.0.2.2, as in the CLI), only the pages
  in `ORIGINS` (default `http://localhost:3000`).

## Run

```sh
bun src/dev.ts                  # ws://localhost:8790/
```

`bun run proxy` in `examples/hello` does the same; the playground in
development connects to it, and `?wisp=URL` (or `?wisp=off`) in the
page's address picks another proxy.

## Deploy

`cloudflare.config.ts` deploys the Worker at `atlantic.sh/opencpu/wisp`
with the [`cf`](https://developers.cloudflare.com/cf/) CLI (`bun install`,
then `bun run deploy`); `cf` builds it with Wrangler. Workers cannot
connect to Cloudflare's own addresses, so sites served by Cloudflare are
out of reach through this proxy.

## License

AGPL-3.0-only (see `LICENSE`), like the platform crates, or a commercial
license from Atlantic.
