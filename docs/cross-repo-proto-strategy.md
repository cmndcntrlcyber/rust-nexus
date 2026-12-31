# Cross-Repo Proto Type Sharing Strategy

> How should `nexus-harness` consume the proto-generated types from
> `nexus-a2a/proto/a2a/v1/a2a.proto`?

## Current Layout

```
rust-nexus/
  nexus-a2a/
    proto/a2a/v1/a2a.proto   ← source of truth
    build.rs                   ← tonic-prost-build (tonic 0.14)
    src/lib.rs                 ← re-exports as `nexus_a2a::pb::*`
```

The `a2a.v1` proto package defines: `Message`, `Part`, `AgentCard`,
`AgentSkill`, `TaskState`, `StreamResponse`, `TaskStatus`,
`RegisteredAgent`, `AuditRecordEvent`, `OperatorTokenReply`,
and the `A2aService` RPC surface.

`nexus-a2a` depends on `nexus-common` and uses Tonic 0.14 (independent
of the workspace-wide Tonic 0.10 used by `nexus-infra`).

## Options

### (a) Cargo path dependency on `nexus-a2a`

`nexus-harness` adds `nexus-a2a = { path = "../rust-nexus/nexus-a2a" }`
(or a git dependency) and directly uses `nexus_a2a::pb::*`.

| Pros | Cons |
|------|------|
| Zero duplication — same generated Rust types | Cross-repo `path` deps require a fixed relative layout or git refs |
| Client + server stubs included for free | Pulls in all of `nexus-a2a`'s transitive deps (Tonic 0.14, nalgebra, prometheus, ed25519-dalek, blake3...) |
| Proto changes immediately visible | Semver coupling: a breaking proto change in rust-nexus breaks nexus-harness at compile time |
| Build script reuses vendored protoc | Tonic version must match; if harness needs Tonic 0.10, the 0.14 types are incompatible at the wire level (they're compatible, but Rust considers them distinct) |

**Best when**: the two repos live in the same workspace (monorepo)
or nexus-harness pins a git rev of rust-nexus.

### (b) Extract a shared `nexus-types` crate

Create a new crate (`nexus-types` or `nexus-proto`) that owns only:
- The `.proto` file
- The `build.rs` that runs `tonic-prost-build`
- The generated `pb` module

Both `nexus-a2a` and `nexus-harness` depend on `nexus-types`. The crate
has no business logic, keeping its dependency footprint minimal (prost,
tonic-prost).

| Pros | Cons |
|------|------|
| Single source of truth for types, no logic coupling | New crate to publish/version/maintain |
| Minimal transitive deps (prost + tonic core only) | Requires moving the proto and build.rs out of nexus-a2a |
| Independent Tonic version: consumers bring their own transport | Proto changes require a nexus-types release before either consumer can update |
| Clean semver boundary | Slight indirection: nexus-a2a re-exports from nexus-types instead of generating directly |

**Best when**: the two repos are truly independent, multiple
consumers need the types, or you want to publish to a private
registry.

### (c) JSON-serializable mirror structs

`nexus-harness` defines its own Rust structs that mirror the proto
messages, annotated with `#[derive(Serialize, Deserialize)]`. The
harness communicates with the C2 via JSON (HTTP REST or JSON-over-gRPC
transcoding) rather than raw protobuf.

| Pros | Cons |
|------|------|
| No shared dependency — repos are completely decoupled | Types drift: a field added to the proto must be manually added to the mirror |
| Works across languages (harness could be Python, Go, etc.) | No compile-time guarantee of wire compatibility |
| No protoc / tonic version coupling | Loses gRPC streaming; bidi RPCs need a different transport (WebSocket, SSE) |
| Trivially testable with serde_json roundtrips | Performance overhead of JSON vs protobuf (negligible for control-plane traffic) |

**Best when**: nexus-harness is a lightweight control-plane client
that doesn't need gRPC streaming, or when language diversity is a
priority.

## Recommendation

**Option (b) — `nexus-types` crate** — strikes the best balance for
this project:

1. `nexus-a2a` and `nexus-harness` both need the full gRPC surface
   (bidi streaming for `SendStreamingMessage` / `StreamHarnessTask`),
   ruling out the JSON mirror approach.
2. The two repos live in separate trees today, making a direct `path`
   dependency fragile.
3. A `nexus-types` crate can be published to a private registry (or
   referenced via git) and versioned independently.
4. The migration is mechanical: move `proto/`, `build.rs`, and the `pb`
   module into `nexus-types`; have `nexus-a2a` re-export
   `nexus_types::pb`.

### Migration sketch

```
nexus-types/           ← new crate
  proto/a2a/v1/a2a.proto
  build.rs
  src/lib.rs           ← pub mod pb { tonic::include_proto!("a2a.v1"); }
  Cargo.toml           ← deps: prost, tonic-prost (0.14)

nexus-a2a/Cargo.toml   ← add: nexus-types = { path/git }
nexus-a2a/src/lib.rs   ← change: pub use nexus_types::pb;

nexus-harness/Cargo.toml ← add: nexus-types = { path/git }
```

No code in either consumer changes beyond the import path of `pb::*`.

### Fallback

If creating a new crate is premature (only one external consumer today),
start with **(a)** using a git dependency:

```toml
nexus-a2a = { git = "...", rev = "..." }
```

This avoids the mirror-struct maintenance burden while deferring the
nexus-types extraction until a second consumer appears.
