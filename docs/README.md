---
type: Guide
title: ml2drender documentation
---

# ml2drender documentation

| Topic | Start here |
| --- | --- |
| Project goals and current capabilities | [Why ml2drender](vision.md) |
| Current priorities | [What to work on next](focus.md) |
| Architecture decisions | [ADR index](decisions/README.md) |
| Open questions and proposed changes | [Issue index](issues/README.md) |
| Rendering backends, display lists and a terminal map | [Design proposal](issues/rendering-backends.md) |
| Renderer measurements, image quality and test coverage | [Report index](measurements/README.md) |
| Interactive maps and the session API | [Workflow support](issues/interactive-map-roadmap.md), [session guarantees](map-sessions.md) and [ADR 0004](decisions/0004-reactivity.md) |
| Style evaluation and renderer integration | [Integration studies](measurements/integration/README.md) |

Each report describes the revisions measured at the time. For the current public API, see the [project README](../README.md).

## Writing for agents and humans

These records are meant to give coding agents clear principles and verifiable facts to work from while staying natural and easy for humans to read and edit. Do not aim for an artificial word limit; optimize for clear, natural prose and unambiguous boundaries.

- **Separate settled principles, open questions and evidence.** Keep architectural principles and rejected alternatives in `decisions/`, open problems and next checks in `issues/`, and reproducible results in `measurements/`. Mixing them makes it harder for humans to scan and causes agents to mistake old proposals for binding rules.
- **Write natural prose that states the why.** Explain the trade-off and what not to do in plain language before diving into details. Clear reasoning prevents repeated debates and stops agents from introducing out-of-scope abstractions.
- **Back claims with reproducible checks.** State the revision, inputs, comparison criteria and commands next to numbers so an agent can verify changes rather than guess.
- **Keep indexes accurate.** Maintain concise summaries and current status in [index.md](index.md) and each directory's `README.md` so both people and agents can locate the right record quickly without reading unrelated files.

## Maintaining the records

Keep each prose paragraph on one source line and let the editor wrap it for display.

Use the latest published [Open Knowledge Format (OKF) specification](https://github.com/open-knowledge-format/open-knowledge-format/blob/main/SPEC.md). When a new version is published, review the changes, migrate existing records, update `okf_version` in the [bundle index](index.md) and validate the entire bundle with the matching official validator. Apply these changes together so the declared version matches the records.

Each record has YAML frontmatter with `type`, `title` matching the first heading, and `status`. Guides are maintained in place and omit `status`. Use relative links to connect related records.

1. Open an `Issue` in `issues/<topic>.md` with `status: draft`. Add the question, alternatives and next check to the [issue index](issues/README.md).
2. Record an experiment as a `Measurement` with `status: stable` under `measurements/` or `measurements/integration/`. Include the revision, inputs, reproduction steps and results. Link it from the issue.
3. When a choice affects the architecture, write a numbered `ADR` in `decisions/`. Start with `draft`. On acceptance, record the date, set `status: stable` and link the decision from the issue and both ADR indexes.
4. Close a resolved issue with `status: deprecated` and a link to the outcome. Move its index entry to a closed section. When a new record replaces an old one, keep the old file and set `superseded_by` to the relative path of its replacement.
