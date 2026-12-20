# Architecture decision records

**ADR before architecture.** Any of these needs an ADR here, committed in the same PR as the code that implements it:

- a new crate, app or platform target;
- a new data source or store;
- a change to auth, tokens or cookies;
- a change to hosting or the deploy path;
- a new wire protocol.

## Naming

`YYYYMMDD-NN-short-slug.md`: the date the ADR was written, then two random digits so that ADRs from the same day don't collide,
then a slug in kebab-case. Example: `20261220-17-rust-rewrite.md`. `adr-001-tv-playback.md` in `docs/` predates this
scheme and stays where it is.

## Status lifecycle

`Proposed` → `Accepted` (once Toni agrees, with the date) → optionally `Superseded by <link>`.

Once merged, an ADR is **append-only**. A later change goes in a dated `## Amendment YYYY-MM-DD: …` section at the end, or
in a new ADR that supersedes it. Only the Status section is edited in place.

## Template

```markdown
# <Decision as a sentence>

Date: YYYY-MM-DD

## Status

**Proposed.** <who chose what, branch, what it builds on>

## Context

<facts that force a decision, with links>

## Options considered

| Option | Cost | What it gives up |
|---|---|---|

## Decision

<numbered, concrete>

## Consequences

<what gets easier, what gets harder, risks>
```
