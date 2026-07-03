# Skills packaging alignment (WP-4)

**Status: aligned to fae's scheme, source-verified. Awaits session-lead
sign-off before skill implementation.**

This document aligns fluers' skill format to fae's **before any skill
frontmatter/injection work**, per `docs/DEV_BRIEF.md` WP-4. fae's scheme is
now understood from their loader source (`crates/fae-daemon/src/skillhost/`),
not the brief's "signed-manifest" premise. Every claim below was verified
against that source during WP-4.

This is a **design-only** work package. No skill code changes here.

---

## TL;DR

The four alignment questions (B1–B4) are **resolved against fae's source**:

- **B1 — Canonical format:** `MANIFEST.json` schema v1, the only format fae's
  runtime consumes. `SKILL.toml` is an inert pi-agent import (no runtime
  references).
- **B2 — Signing:** integrity-only (SHA-256 checksums); **no skill provenance
  signing**. The manifest reserves a `signature` field that the loader
  tolerates-and-ignores. Fluers leaves a signing hook empty.
- **B3 — `integrity: null` policy:** **gated on executability, not global.**
  Instruction-only skills (no `scripts/` dir) permit null/absent integrity.
  Executable skills (have `scripts/`) **require** a populated integrity block;
  null/missing → quarantine (fail-closed). *(This corrects an earlier draft
  that proposed a global fail-closed default — that would have wrongly rejected
  fae's instruction-only skills.)*
- **B4 — Checksum scope & canonicalization:** mirror fae's `integrity.rs`
  exactly (explicit map, closed executable content, `safe_join` path
  validation, sha256-only, discovery + pre-execution re-verify).

Remaining gate: **session-lead sign-off** on adopting fae's integrity-only,
executable-vs-instruction policy before fluers implements skill loading.

---

## The fae scheme (source-verified)

### Skill = directory with `SKILL.md` + optional `MANIFEST.json` + optional `scripts/`

Fae's loader (`crates/fae-daemon/src/skillhost/mod.rs`) keys a skill's
**identity** off `SKILL.md` YAML frontmatter (`name`/`description`) — the
identity layer — and gates **execution** off `MANIFEST.json` — the integrity
layer. Two skill classes (`mod.rs:46-49`):

- **Executable** — has a `scripts/` directory. Requires a verified manifest to
  run.
- **Instruction-only** — no `scripts/`. Manifest is optional; activates freely.

> **Alignment note (corrected):** fluers' current `skill.rs` parses `SKILL.md`
> YAML frontmatter for `name`/`description`. This is **aligned** with fae's
> identity layer — it is *not* a forbidden "third format." Only expanded
> metadata (capabilities, allowedTools, riskTier, integrity) must live in the
> `MANIFEST.json` sidecar, not in frontmatter.

### `MANIFEST.json` — schema v1 (`manifest.rs`)

| Field | Purpose |
|---|---|
| `schemaVersion` | must be `1` (executable skills) |
| `capabilities` | e.g. `["execute"]` / `["instructions"]`; executable must declare `execute` |
| `allowedTools` | executable must include `run_skill` |
| `allowedDomains` / `dataClasses` | egress / data classification |
| `riskTier` | `"low"` / `"medium"` / … |
| `timeoutSeconds` | executable: must be `5..=600` |
| `allowNetwork` / `allowSubprocess` | network / subprocess gates |
| `integrity` | `{ algorithm, checksums, signature }` or `null` |

`validate_executable` (`manifest.rs:82`) fail-closes on any of: wrong schema
version, timeout out of range, empty capabilities, missing `execute`
capability, missing `run_skill` tool, or missing integrity block.

### Integrity (`integrity.rs::verify`)

- **Algorithm:** `sha256` only (algorithm name matched case-insensitively).
- **Map:** explicit `relative-path → lowercase-hex-digest` map — **not** "all
  files." Digests compared with `eq_ignore_ascii_case`, trimmed.
- **Closed executable content:** `SKILL.md` MUST be a declared key
  (`skill_md_not_declared`); any `scripts/*.py` on disk not in the map →
  quarantine (`undeclared_script:scripts/x.py`). Non-`.py` files (e.g.
  `__pycache__/*.pyc`) are intentionally **not** enumerated — they never trip
  the gate.
- **Path canonicalization (`safe_join`):** rejects absolute paths and every
  non-`Normal` component (`..`, `.`, root, prefix) → `checksum_path_escape`.
  No symlink resolution, no case-folding — paths matched case-sensitively as
  stored, with forward slashes (`scripts/build.py`).
- **Timing (threat-model critical):** verified at **discovery** AND
  re-verified **fresh-from-disk immediately before both `activate` and `run`**
  (`mod.rs::reverify`, called from `activate` and `run`) — so a file swapped
  between load and use is caught. Fluers must mirror this pre-execution
  re-verify, not just a load-time check.

### Signing

No skill-specific signing exists or is wired. The manifest schema *reserves* a
`signature` field, but the loader tolerates-and-ignores it (serde skips
unmodeled keys). `fae-envelope-gate` signs **P2P message envelopes**
(DirectMessage/ConsentReceipt/…), a separate domain; it never touches skill
manifests. → Fluers adopts **integrity-checked-only**, with an empty signing
hook reserved for future provenance work.

---

## Fluers' alignment decisions

1. **Format:** `MANIFEST.json` schema v1 + `SKILL.md` (identity via frontmatter,
   execution/integrity via sidecar). `SKILL.toml` ignored entirely. No third
   format.
2. **Signing:** integrity-only (empty `signature` hook, tolerated-and-ignored,
   matching fae). No provenance today.
3. **Null-integrity policy (gated on executability):**
   - Instruction-only skills (no `scripts/`): manifest optional, null/absent
     integrity permitted, activate freely.
   - Executable skills (`scripts/` present): manifest **required**, must
     validate per `validate_executable`, must carry a populated SHA-256
     integrity block. Null/missing/anomaly → quarantine (fail-closed).
4. **Checksum/integrity verification:** mirror fae's `integrity.rs` verbatim —
   explicit map, `SKILL.md` must be declared, closed `scripts/*.py`, non-`.py`
   ignored, `safe_join` path validation, sha256-only, discovery + pre-execution
   re-verify.

## Remaining gate

**Session-lead sign-off** on the policy above (integrity-only, executable-vs-
instruction) before fluers implements skill loading. This is the explicit WP-4
acceptance gate. No merge until signed off.

---

## References (fae source, verified during WP-4)

- `crates/fae-daemon/src/skillhost/mod.rs` — `discover`, `activate`, `run`,
  `reverify`; `Executable`/`Instruction` enum; quarantine reasons.
- `crates/fae-daemon/src/skillhost/manifest.rs` — `SkillManifest::parse`,
  `validate_executable`; schema v1 fields.
- `crates/fae-daemon/src/skillhost/integrity.rs` — `verify`, `safe_join`,
  `sha256_file`.
- `rg "SKILL\.toml" crates/ native/` → no runtime hits (confirms inert).
- `docs/DEV_BRIEF.md` WP-4 — the work package this satisfies.
