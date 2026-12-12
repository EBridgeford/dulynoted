# Project rules for every agent

Read this before any work in this repo. It applies to the main session, orchestrators, workers and subagents alike,
and it overrides anything in `docs/`, `.orch/` or a brief that says otherwise.

## No backwards compatibility. Fall forward only.

The user's rule, verbatim (2026-12-12):

> This project should have no steps taken to ensure backwards compatbility. During this stage it has no users, data
> does not need to work even between commits, we only fall forward. This to prevent cruft from accumulating early on
> in the process when it serves no value. When I say and only after that do we concern ourselves with backwards
> compatbility.

What that means in practice:

- Change formats, schemas, wire protocols, APIs, CLI flags, config keys and file layouts in place. The new shape
  replaces the old one in the same commit.
- Do not write migrations, schema or format version negotiation, upgrade paths, compatibility shims, fallback
  decoders for old data, deprecated aliases, or feature flags that keep an old path alive.
- Do not keep old code "just in case". When a design is superseded, delete what it replaces, including its tests,
  docs, scripts and nix modules.
- Old data is disposable. If a change makes an existing database, browser storage or test fixture unreadable,
  recreate it; do not add code to read it.
- Do not justify a design by "needs no migration" or "stays compatible with". That is not a goal here.
- Every component (service, CLI, MCP server, web page) is built and deployed from the same commit. Never handle a
  peer that runs an older one.
- If a brief, doc or code comment asks for compatibility work, this rule wins: skip it and say so in your report.

This holds until the user says otherwise. Only the user can end it; no agent may decide the project has reached
that point.

It is a rule about code and formats. It is not permission to delete data on a real device or machine (a deployed
database, the notes on it) without asking first.