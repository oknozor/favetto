# Remote access

The daemon, the TUI and the GPUI desktop client speak the same wire protocol over
either a Unix socket or a token-authenticated WebSocket, so "remote" is just a
transport choice. This page covers attaching the TUI from another machine; the
desktop client uses the same HTTP/SSE endpoint (see the
[GPUI desktop client](./desktop-client) page).

## Token attach

On first start the daemon writes a bearer token to `<data_dir>/token`
(`~/.local/share/favetto/token` by default, mode `0600`). Copy it to the client
machine and point the TUI at the daemon's WebSocket:

```bash
favetto tui --remote ws://HOST:7878/rpc --token-file ~/.local/share/favetto/token
```

If the daemon listens somewhere else, set `--listen` on the daemon and use the
same address here. `FAVETTO_URL` provides a default remote URL so you can run
`favetto tui` with no flags:

```bash
export FAVETTO_URL=ws://HOST:7878/rpc
favetto tui
```

## TLS (`wss://`)

The client attaches over TLS when the URL uses the `wss://` scheme:

```bash
favetto tui --remote wss://HOST:7878/rpc --token-file ~/.local/share/favetto/token
```

The TLS handshake is validated against the bundled Mozilla root store; there is
no flag to accept an invalid certificate. `wss://` is what makes remote attach
safe over an untrusted network, and the connect timeout still bounds a stalled
handshake.

There are two supported deployments:

- **Plaintext behind a TLS-terminating reverse proxy (recommended).** The daemon
  keeps serving `ws://` (loopback by default) and the proxy (nginx, Caddy,
  Traefik, …) terminates TLS and forwards the WebSocket upgrade. Clients use
  `wss://PROXY_HOST`. No daemon change is required; make sure the proxy forwards
  the `Authorization` header and the `/rpc` upgrade path.
- **Direct `wss://` endpoint.** If something else already terminates TLS in
  front of the daemon (or you front it yourself), point the client straight at
  the `wss://` endpoint. Certificate validation applies to whatever host the URL
  names.

`wss://` also works with pairing: `exchange_pair_code` rewrites the WebSocket
scheme to `https://` and strips the `/rpc` path for the one-off
`POST /pair/exchange` call, so
`favetto tui --remote wss://HOST:7878/rpc --pair-code 123456` talks to
`https://HOST:7878` and then attaches over the validated WebSocket.

## Username & password login

Copying the token works for a trusted machine, but a client on another machine
cannot run a command on the daemon host. Create an account there once:

```bash
favetto user add alice
# Password for alice: ************
# password set for user alice
```

`favetto user` reads the password from stdin (never from argv) and stores only an
argon2id hash in the daemon's SQLite database; `favetto user passwd <name>`
resets it, and `favetto user list` / `favetto user remove <name>` manage the
roster. The database is opened directly, so none of these needs a running daemon.

A remote client then authenticates itself:

```bash
favetto tui --remote wss://HOST:7878/rpc --user alice --password '…'
```

Omit `--password` to be prompted on stderr. Under the hood the client calls
`POST /auth/login` with `{"username", "password"}` and receives the same bearer
token the pairing flow returns. Failed attempts are rate-limited per
`(username, client)` (`[auth].login_rate_limit` / `login_window_secs`).
Set `[auth].require_tls = true` to reject non-loopback logins that did not
arrive over HTTPS (directly or via a proxy that sets `X-Forwarded-Proto:
https`). If no user exists yet, the daemon refuses remote logins and tells the
client to run `favetto user add`.

## OAuth/OIDC login

For deployments with an existing identity provider (e.g. PocketId, Keycloak,
Authentik), the daemon can delegate authentication to an OIDC provider instead
of managing local username/password accounts.

### Daemon configuration

```toml
[auth.oauth]
enabled = true
issuer = "https://pocketid.example.com"
client_id = "favetto"
client_secret = "your-client-secret"
external_url = "https://favetto.example.com"  # public URL of this daemon
scopes = ["openid", "profile", "email"]
# Optional: restrict access by claim
# claim_mappings = ["groups=favetto-users:admin"]
```

The daemon discovers the provider's endpoints via
`<issuer>/.well-known/openid-configuration`. Register a client with your
provider using:

- **Redirect URI:** `<external_url>/auth/oauth/callback`
- **Grant type:** Authorization Code
- **Scopes:** `openid profile email` (or as configured)

### Login flow

1. The client directs the user to `GET /auth/oauth/login` on the daemon.
2. The daemon redirects to the provider's authorization endpoint.
3. The user authenticates with the provider.
4. The provider redirects back to `/auth/oauth/callback` with an authorization code.
5. The daemon exchanges the code for tokens, validates the ID token against the
   provider's JWKS, and returns the ID token to the client.
6. The client uses the ID token as a bearer token on `/rpc` and `/worker` endpoints.

### Client usage

```bash
# 1. Open the login URL in a browser
open https://favetto.example.com/auth/oauth/login

# 2. After successful login, the callback returns JSON with the id_token.
#    Use it as the bearer token:
favetto tui --remote wss://favetto.example.com/rpc --token-file /path/to/id_token
```

The ID token is a JWT signed by the provider. The daemon validates its signature
against the provider's JWKS, checks the issuer and audience, and enforces any
configured `claim_mappings` before accepting it.

### Claim mappings

Use `claim_mappings` to restrict which users can authenticate. Each entry has
the format `claim_name=claim_value:role`:

```toml
# Only allow users in the "favetto-users" group
claim_mappings = ["groups=favetto-users:admin"]

# Only allow a specific email
claim_mappings = ["email=alice@example.com:admin"]
```

When `claim_mappings` is empty (the default), any user who can authenticate
with the provider is accepted.

## Pairing

Copying the token is fine for a trusted machine. For a one-off session, ask the
daemon for a short-lived code and exchange it for the token during attach.
`POST /pair/generate` is bearer-guarded, so `favetto pair` reads
`<data_dir>/token` on the daemon host and sends it:

```bash
# on any machine that can reach the daemon's HTTP endpoint
favetto pair --url http://HOST:7878
# pairing code (valid 60s): 123456
# attach with: favetto tui --remote ws://HOST:7878/rpc --pair-code 123456
```

```bash
favetto tui --remote ws://HOST:7878/rpc --pair-code 123456
```

The code is valid for 60 seconds and is consumed on first use. Under the hood
`favetto pair` calls `POST /pair/generate` (with the daemon bearer token, read
from `<data_dir>/token` or `--token-file`); the client calls
`POST /pair/exchange` with the code to obtain the token. Use `--token-file` when
the token lives somewhere other than the default.

The whole pairing flow remains the local/one-off option; username + password
login is the self-service path for a fresh device.

## Rotate the token

If the token leaks, rotate it on the daemon host:

```bash
favetto token-rotate
# new token written to /home/you/.local/share/favetto/token
```

Existing clients keep working until their next connection; use `--data-dir` to
rotate a token outside the default location.

## Security

- The WebSocket API rejects requests without a valid bearer token
  (`-32001 Unauthorized`).
- A bearer token sent over `ws://` is plaintext on the wire; use `wss://` (or a
  TLS-terminating proxy) whenever the network is not fully trusted.
- The Unix socket is local and trusted; anyone who can open it can control the
  daemon.
- The pairing code is short-lived and single-use. `POST /pair/generate` now
  requires the bearer token, so it is no longer an unauthenticated token source;
  treat it as a local bootstrap command.
- Username/password login is rate-limited per `(username, client)` and hashes
  passwords with argon2id. Enable `[auth].require_tls` and put the daemon behind
  a TLS-terminating proxy when the network is not trusted.
- OAuth/OIDC ID tokens are validated against the provider's JWKS with issuer
  and audience checks. Use `claim_mappings` to restrict access to specific
  users or groups. Always use `wss://` (or a TLS-terminating proxy) when OAuth
  is enabled, since the authorization code and ID token are transmitted over
  the wire.

See the [CLI reference](../reference/cli) for every flag, and the
[remote API reference](../reference/remote-api) for the protocol.
