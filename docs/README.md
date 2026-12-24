---
type: Guide
title: ml2drender documentation
---

# ml2drender documentation

| Topic | Start here |
| --- | --- |
| Architecture decisions | [ADR index](decisions/README.md) |
| Open questions and proposed changes | [Issue index](issues/README.md) |
| Rendering backends, display lists and a terminal map | [Design proposal](issues/rendering-backends.md) |
| Renderer measurements, image quality and test coverage | [Report index](measurements/README.md) |
| Interactive maps and the session API | [React and Svelte roadmap](issues/interactive-map-api.md) |
| Style evaluation and renderer integration | [Integration studies](measurements/integration/README.md) |

The reports come from [ml-style-vm at 833b028](https://github.com/MIERUNE/ml-style-vm/tree/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/render). Each report describes the revisions measured at the time. For the current public API, see the [project README](../README.md).

## Maintaining the records

Keep each prose paragraph on one source line and let the editor wrap it for display.

Use the latest published [Open Knowledge Format (OKF) specification](https://github.com/open-knowledge-format/open-knowledge-format/blob/main/SPEC.md). When a new version is published, review the changes, migrate existing records, update `okf_version` in the [bundle index](index.md) and validate the entire bundle with the matching official validator. Apply these changes together so the declared version matches the records.

Each record has YAML frontmatter with `type`, `title` matching the first heading, and `status`. Use relative links to connect related records.

1. Open an `Issue` in `issues/<topic>.md` with `status: draft`. Add the question, alternatives and next check to the [issue index](issues/README.md).
2. Record an experiment as a `Measurement` with `status: stable` under `measurements/` or `measurements/integration/`. Include the revision, inputs, reproduction steps and results. Link it from the issue.
3. When a choice affects the architecture, write a numbered `ADR` in `decisions/`. Start with `draft`. On acceptance, record the date, set `status: stable` and link the decision from the issue and both ADR indexes.
4. Close a resolved issue with `status: deprecated` and a link to the outcome. Move its index entry to a closed section. When a new record replaces an old one, keep the old file and set `superseded_by` to the relative path of its replacement.
