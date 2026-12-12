# Emptyhand threat model

Revised 2026-12-12, for release 0.2.0. Revisit it after any change to what Emptyhand reads, serves or stores
(H-02), and at the next scheduled audit (2027-03-10).

## What Emptyhand is

A local coding agent. A model, either hosted or served locally, chooses shell commands, and Emptyhand runs them as
the user. There are four ways in: the command line and terminal interface, a web server on loopback that the
browser and desktop interfaces use, an ACP endpoint on stdin/stdout for editors, and an MCP client to tool servers
the user configures. Sessions are kept on the user's machine.

## The boundary we do not defend: the model's commands

**Emptyhand has no sandbox and no approval prompt.** A model can do anything the user can do in a terminal, and so
can anyone who can steer the model, for example through a prompt injection in a web page, an issue or a file. That is
the product's design, stated in the README and SECURITY.md, and it is risk R-001 in the register. The control is
where Emptyhand runs: a container or a virtual machine for untrusted work. `emptyhand-runtime` is built for exactly
that.

Everything below defends the user from parties that should *not* get to run commands or read secrets: those who
never reach the model's turn, or who try to go around it.

## Assets

| asset | where it lives | why it matters |
|---|---|---|
| The user's machine | — | Emptyhand runs commands there |
| Provider API keys | the environment, or sealed in `keys.redb` under `store.key` | billable, and they identify the user |
| The web server's token | `web.json` (private from creation), the page's local storage | it is equal to a shell: it can open terminals |
| Sessions: transcripts, call traces, outputs, exports | `$EMPTYHAND_HOME/sessions`, the encrypted store | they hold repository contents and command output |

## Adversaries and their paths

| # | adversary | what they control | path in | defence | status |
|---|---|---|---|---|---|
| 1 | the author of a repository or folder the user opens | every file in it, `.git/config` included | git hooks or fsmonitor when the interface reads the branch; files opened from the interface; `AGENTS.md` and skills | git runs with `core.fsmonitor=false`; files open through the OS handler, never `cmd`; project instructions load only after `emptyhand trust` | fixed (F-01, F-02) |
| 2 | whoever sends the user a session folder | its config, journal and files | a config that sends the user's key to their host; a journal naming a file outside the session; links in it | an imported API address off this machine is replaced by the provider's own; outputs are read only from inside `log/outputs`; copies skip links; `:` refused in an id | fixed (F-03, F-06, F-07, F-08) |
| 3 | a prompt injection steering the model's output | text the model writes | script in the page or an export; links that fetch | the page renders Markdown without raw HTML; exports link only to web addresses and fetch nothing | fixed (F-04) |
| 4 | a malicious or compromised model server or MCP server | every byte it sends | huge lines and bodies; malformed streams that crash the reader | every read has a size limit; malformed input is an error; fuzzed over 26,300 inputs | fixed (P8, 16ef019) |
| 5 | another process or user on the same machine | the loopback port; any file it can read | taking the port before the server; reading the token file; reading the launcher's arguments | token file 0600 in a 0700 home; the client sends its token only to a server that proves it holds it (HMAC over a nonce); the browser gets a one-use, 120 s login instead of the token | fixed (F-10, F-11); see residuals |
| 6 | a web page open in the user's browser | requests to 127.0.0.1 | DNS rebinding, cross-site requests, a leaked asset link | Host and Origin checked on every request; a token compared in constant time; tickets scoped to one path; the event stream has its own ticket | fixed (F-05, F-09) |

## Residual risks

These risks are accepted, with their reasons. They are kept current in the register in
[security/use-protection-please.md](security/use-protection-please.md).

- **R-001: commands run as the user.** This is the design; see above.
- **R-002: whoever can read `$EMPTYHAND_HOME` can read saved keys and sessions.** The store key sits beside the
  store, so encryption at rest protects copies and backups of the store, not a reader with the user's own
  permissions. An OS keychain would close this, at the cost of a platform dependency on every target.
- **R-003, on Windows: `web.json` carries no explicit ACL.** It inherits the user profile's ACL, which other
  ordinary users cannot read. On Unix it is 0600.
- **R-003, the one-use login:** a local process that reads the browser launcher's arguments and redeems the login
  first gets a session. The real browser then shows that the link was already used, so the theft is visible. A
  process that can read another process's arguments already runs as the user.
- **R-004: child processes inherit the environment.** MCP servers, hooks, terminals and the model's commands see
  API keys that are in the environment. Keys saved with `emptyhand login` are not in the environment.

## Cryptography

- AES-256-GCM for data at rest (RustCrypto, through `spacedb-store`), with random 96-bit nonces and rows bound as
  associated data.
- HMAC-SHA256 for the server's proof of the token (RustCrypto `hmac`).
- TLS through rustls. Its default provider, aws-lc-rs, carries C and assembly. It is kept because it is the
  provider rustls supports and audits, and it offers the hybrid post-quantum key exchange (X25519MLKEM768) that
  rustls 0.23 negotiates by default.
- **No long-lived asymmetric keys are owned.** The store key is symmetric (AES-256), so the post-quantum migration
  concerns only TLS, which the hybrid key exchange already covers.
