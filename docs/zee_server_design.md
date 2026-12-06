# `zee-server` & Remote Editing Architecture (Future Design)

> **Status**: Future Plan (Not yet implemented)  
> **Related Roadmap**: `app_todo.md` — Phase 26

## 1. Goals & Design Principles

1. **Remote Editing (`zee` Client → `zee-server`)**
   - Run a lightweight standalone daemon (`zee-server`) on a remote Linux/macOS/Windows machine.
   - Connect from `zee` (GUI / TUI) over LAN, SSH port forwarding, or Tailscale to browse and edit remote files seamlessly (similar to VS Code Remote / `code-server`).
   - **Zero remote-protocol bloat in `zee` core**: All `zee-server`-specific client logic MUST live in a **Lua plugin** (`zee-remote` in `zee-plugins`), NOT hardcoded inside `zee`.
2. **Standalone Web Interface (`zee-server` → iPad / Browser)**
   - Run `zee-server` locally on macOS / Windows (or remotely on Linux) as a standalone daemon and open it from an iPad Safari / desktop browser to edit files directly in a Web UI.
   - **Single daemon binary** serves both the JSON API (used by both the Lua plugin and the Web UI) and the embedded Web UI assets — avoiding duplicate server codebases.

---

## 2. Three-Layer Architecture (Strict Separation of Concerns)

```text
[ iPad Safari (PWA / Web UI) ] ──┐
                                 ├── HTTP/JSON (+ SSE) ──▶ [ zee-server (Standalone Daemon) ]
[ Zee GUI/TUI + Lua Plugin ] ────┘    (Tailscale / SSH / LAN)   ├─ Local FS operations (sandboxed)
                                                                └─ Embedded Web UI (SPA)
```

### Layer 1: `zee-server` (Separate Repository / Standalone Rust Binary)
- Independent lightweight Rust daemon (e.g., `axum` + `tokio`), zero runtime dependencies (no Node.js required on target host).
- Serves:
  1. **Versioned HTTP/JSON API (`/api/v1/*`)** shared identically by the Lua plugin and the Web UI.
  2. **Embedded Web UI** bundled into the single executable via `rust-embed` (or equivalent).
- Runs via CLI (`zee-server --root ~/Documents --bind 127.0.0.1:7777`) or OS service (`systemd` / `launchd` / Windows Service).

### Layer 2: `zee` Core (Minimal Protocol-Agnostic `fs_provider` Contract)
Following the same decoupling pattern established for `capabilities.vcs_provider`:
- Add a generic **`capabilities.fs_provider = true`** virtual filesystem (VFS) plugin contract in `zee-core`:
  - `fs_list(uri)` → directory entries (`name`, `uri`, `is_dir`, `size`, `mtime`)
  - `fs_read(uri)` → `{ content, etag, encoding, line_ending, read_only }`
  - `fs_write(uri, content, etag)` → `{ ok, etag, conflict, error }`
  - `fs_mkdir(uri)` / `fs_rename(from_uri, to_uri)` / `fs_delete(uri)`
  - `fs_search(root_uri, query)` → server-side search matches
- Add a single generic Lua host helper **`zee.http_request(opts)`** backed by `zee-core`'s existing `ureq` dependency (negligible binary size impact).
- `zee` core never knows about `zee-server`, SSH, Tailscale, or any specific remote protocol; future plugins (SFTP, WebDAV, Google Drive, S3) can reuse the exact same `fs_provider` contract.

### Layer 3: `zee-remote` Lua Plugin (in `zee-plugins`)
- Declares `capabilities.fs_provider = true`.
- Manages remote connection profiles (URL, auth token, display name) and translates `fs_*` calls into `zee.http_request` calls to `zee-server`.

---

## 3. Protocol Design: HTTP/JSON (+ Optional SSE)

HTTP/JSON is chosen over WebSocket / gRPC as the primary transport:
- **Simple & Lua-friendly**: Works cleanly with `zee.http_request` on `background_executor` without persistent socket state machines.
- **Universal Web UI support**: iPad Safari uses standard `fetch()` against the exact same endpoints.
- **Network-friendly**: Traverses SSH port forwarding, Tailscale (`tailscale serve`), and reverse proxies effortlessly.

### Minimal API Surface (`/api/v1`)
| Method & Path | Purpose |
| :--- | :--- |
| `GET /api/v1/health` | Server version, capabilities, root folder display name |
| `GET /api/v1/tree?path=...` | List directory contents (lazy single-level) |
| `GET /api/v1/file?path=...` | Read text file + `etag` (for optimistic concurrency) + metadata |
| `PUT /api/v1/file?path=...` | Save file with `If-Match: <etag>` optimistic lock (prevents silent overwrite between iPad & desktop) |
| `POST /api/v1/mkdir` | Create directory |
| `POST /api/v1/rename` | Rename / move file or directory |
| `DELETE /api/v1/path?path=...` | Delete file or directory |
| `GET /api/v1/search?q=...` | Server-side fast project search (returns matched lines only) |
| `GET /api/v1/events` *(Phase 4)* | Optional Server-Sent Events (SSE) stream for external file change notifications |

---

## 4. Web Interface Design (iPad-First Usability)

- **Editor Component**: **CodeMirror 6** (preferred over Monaco for mobile/iPad Safari):
  - Lightweight bundle, fast load on iPad, strong touch selection & software/hardware keyboard handling, reliable Japanese IME composition.
  - Supports Markdown & multi-language syntax highlighting, line numbers, word wrap, search/replace, and optional Vi mode.
- **Single-Binary Delivery**: Pre-built static SPA assets embedded directly inside `zee-server`.
- **PWA Support**: `manifest.json` + touch icons so iPad users can "Add to Home Screen" for a full-screen, browser-chrome-free editing experience.

---

## 5. Security Model

Because `zee-server` exposes local filesystem read/write access:
1. **Localhost by Default**: Bind to `127.0.0.1` unless explicitly overridden via `--bind`.
2. **Mandatory Authentication**:
   - Auto-generate a cryptographically random token on startup (or accept `--token` / env var).
   - API clients send `Authorization: Bearer <token>`; Web UI exchanges login token for an `HttpOnly; SameSite=Strict` session cookie.
   - Optional terminal QR code at startup for one-scan iPad login.
3. **Strict Root Confinement**: Canonicalize all resolved paths (`canonicalize`) and enforce `starts_with(canonical_root)` on every read, write, rename, delete, and symlink target to prevent path traversal.
4. **Transport Encryption**:
   - Recommended paths: **Tailscale** (WireGuard encryption + `tailscale serve` automatic HTTPS) or **SSH port forwarding** (`ssh -L 7777:127.0.0.1:7777 user@host`).
   - Optional `--tls-cert` / `--tls-key` flags for direct LAN HTTPS.

---

## 6. Phased Roadmap

- **Phase 1 — `zee-server` Standalone Daemon & Web UI (MVP)**:
  - Separate repository (`zee-server`) with Rust HTTP/JSON API, token auth, root sandboxing, and embedded CodeMirror 6 Web UI (enables Mac/Windows → iPad editing immediately).
- **Phase 2 — Generic `fs_provider` Contract in `zee`**:
  - Add `capabilities.fs_provider = true` and `zee.http_request` to `zee-core`, plus VFS routing in `FileTree` / `Editor` / `Workspace` (kept 100% protocol-agnostic).
- **Phase 3 — `zee-remote` Lua Plugin in `zee-plugins`**:
  - Implement connection profile management and `zee-server` API bindings in Lua so Zee GUI/TUI can edit remote servers natively.
- **Phase 4 — Enhancements**:
  - Terminal QR login, iPad PWA polish, SSE external-change notifications, and optional remote VCS integration.
