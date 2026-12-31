# Technique Registry — v3.8 Consolidation Status

## v3.8 Plan

> Consolidate 3 related MITRE ATT&CK technique crates into a single module
> with a registry pattern for dispatch.

## Current State (complete)

The consolidation is **done**. The architecture:

| Layer | Location | Role |
|-------|----------|------|
| Trait | `nexus-common/src/technique.rs` | `AttackTechnique` trait (shared across all crates) |
| Registry | `nexus-agent/src/registry.rs` | `TechniqueRegistry` — feature-gated `build()`, `dispatch()` |
| T1059 | `nexus-t1059-command-scripting/` | Command and Scripting Interpreter |
| T1547 | `nexus-t1547-boot-logon-autostart/` | Boot or Logon Autostart Execution |
| T1021.006 | `nexus-t1021-006-winrm/` | Remote Services: Windows Remote Management |

### Registration pattern

Each technique crate exposes a top-level `register()` function:

```rust
pub fn register() -> Vec<Box<dyn AttackTechnique>>
```

The agent's `TechniqueRegistry::build()` calls each `register()` behind
its feature gate (`#[cfg(feature = "t1059")]`, etc.) and indexes by
primary `task_type` for O(1) dispatch.

### Feature flags (nexus-agent/Cargo.toml)

| Feature | Technique |
|---------|-----------|
| `t1059` | Command scripting |
| `t1547` | Boot/logon autostart |
| `t1021-006` | WinRM remote services |

Named engagement profiles bundle them:

- `persistence-kit` = t1547
- `lateral-movement` = t1021-006
- `red-team-windows` = t1059, t1547, t1021-006

### Trait surface (`AttackTechnique`)

- `technique_id()` — MITRE ATT&CK ID (e.g. "T1059")
- `name()` — Human-readable label
- `tactics()` — ATT&CK tactic categories
- `platforms()` — Supported platforms
- `capabilities()` — Advertised capability strings for the C2
- `task_types()` — Dispatch keys
- `execute(ctx, params)` — Async execution
- `validate(params)` — Pre-flight parameter validation

## Bridge layer for nexus-harness

`nexus-harness` (separate repository) can consume this via:

1. **Cargo path dependency** on `nexus-common` to get the
   `AttackTechnique` trait, `TechniqueParams`, and `TechniqueResult`
   types.
2. **Feature-gated technique crates** as optional dependencies,
   mirroring the agent's pattern.
3. The registry's `capabilities()` and `list_techniques()` methods
   produce the metadata a harness needs for task routing without
   importing technique implementations.

No further consolidation work is needed. Future technique crates
(e.g. T1055 Process Injection) register by adding a crate, a feature
flag, and one `#[cfg(feature = "...")]` block in `registry.rs`.
