---
type: Guide
title: What a map session guarantees
---

# What a map session guarantees

This guide is for authors of framework adapters and applications that build on `MapSession`. It states what they can rely on in Wasm and Node. [ADR 0004](decisions/0004-reactivity.md) gives the reasons, the [README](../README.md#declarative-map-sessions) shows the API, and the [roadmap](issues/interactive-map-roadmap.md) lists what is missing.

The shared [session tests](../packages/ml2drender/tests/session.ts), [overlay tests](../packages/ml2drender/tests/overlays.ts) and [query tests](../packages/ml2drender/tests/queries.ts) check these rules. The [session fuzzer](../packages/ml2drender/tests/session-fuzz.ts) compares edited sessions with fresh ones.

## Who owns what

| What the application does | Boundary | Owner |
| --- | --- | --- |
| Declare persistent state | Submit one complete `MapSnapshot` after a committed UI update. Omitting a previously supplied override clears it. | The app owns style, scoped overlays, view, runtime images, global and feature state. |
| Ask for a redraw | `session.subscribe(invalidate)` signals an applied change or resource arrival. The host schedules `render(nowMs)` and observes `needsRedraw`. | The host owns time and scheduling. The core reports needs and consumes responses. |
| Read what is visible | `session.presented` holds the last successful presentation. Its revision identifies the declaration and its sequence identifies the frame within the session. | The session publishes immutable coordinates and an optional index of displayed circles, fills, lines and placed symbols. |
| Perform an action | Camera helpers such as `transformMercatorView`, `fitMercatorBounds` and `createMercatorMotion` calculate proposed views. | The app accepts, modifies or rejects each proposal. Submitting the same state again never restarts a motion. |
| Observe progress and errors | Read submission outcomes and frame flags. Wasm progressive sessions report download failures through `onError`. | A host loader handles I/O and cancellation. |

Keep framework dependencies in adapters. An adapter collects declarations from committed UI updates, and its cleanup releases only the registration it created. It does not need to order source and layer deletions, rewrite image names or wait for a style-load event.

## Submission outcomes and disposal

A session captures its input during `submit`, before the first wait, so later changes to the same objects do not leak in. `submit(next)` settles with `applied`, `unchanged`, `rejected`, `superseded` or `disposed`. Settling does not wait for tiles.

An exact repeat of a pending submission shares its promise. A newer valid declaration supersedes a pending one. A newer invalid one leaves it alone.

Suppose A is applied and the host submits B and C before either commits.

| B | C | B outcome | C outcome | Applied state |
| --- | --- | --- | --- | --- |
| Valid | Valid, distinct from A and B | `superseded` | `applied` | C |
| Valid | Different, invalid style with a valid camera | `applied` | `rejected` | B, including B’s camera |
| Valid | Return to A | `superseded` | `unchanged` | A |

With A already on screen, submitting A has four distinct outcomes.

| Applied | Pending | Action |
| --- | --- | --- |
| A | None | Return `unchanged` without a backend update |
| A | B | Supersede B and return `unchanged` |
| B | None | Apply A again and reject late B frames once A is applied |
| B | A | Share the pending submission for A |

`dispose()` can be called repeatedly. It detaches subscriptions, settles pending and future submissions as `disposed`, suppresses late draws and releases owned resources as work in progress finishes. A new session can reuse the same IDs immediately.

## When a click happens during a pan

1. Display A. A marker and a click handler both use A's coordinate transform.
2. Submit B. B may already be applied, loading or rendered. The marker stays at A until the host actually displays B.
3. Call `presentFrame(b, commit)` after any asynchronous preparation, or `present(b, draw)` for synchronous access to a software image. Both check the sequence and the revision. A stale frame or a throwing callback leaves A's camera and hit index available. After a successful commit, subscribers see B.
4. Dispose the session. Its store becomes empty. A camera read earlier still converts coordinates, but its features can no longer be queried.

Redraw requests and display notifications are separate. A component can move a marker without scheduling another map render.

## Scoped overlays

An overlay and the base can both have a source `points` and a feature 42. Identify a feature by its scope, source, source layer and ID before applying a selection. Overlays share the base sprite and the session's [runtime images](../README.md#declare-runtime-images).

| Final declaration | Result |
| --- | --- |
| A source and its last layer leave in either order | Remove both without a transient error |
| An overlay layer lacks its local or declared base source | Keep it inactive with a diagnostic and retry when the source returns |
| A declared source lacks tiles | Apply the revision and load them |
| An image is missing | Evaluate available fallbacks and reevaluate consumers on arrival |
| An overlay's `beforeId` or `slot` has no anchor in the base | Append in overlay order and restore placement when the anchor returns |
| Duplicate or empty scope | Reject the entire submission |
| Invalid overlay style or state | Reject by default. With `overlayErrorPolicy: 'retain-last-valid'`, retain the last applied fragment in that scope or omit a new scope |

Recovery uses the last applied declaration, even if it has yet to reach the screen. A recovered error appears only on the submission that met it. Errors outside an individual scope still reject the whole declaration.

## Queries of the displayed frame

With `queryable: true`, a query uses the placement, draw order and scoped IDs of the last successful presentation. With A displayed and B already rendered, a click hits A, also after a failed draw of B. Once B is shown, the same pointer picks B. A saved map whose index has been replaced throws instead of answering for a newer frame.

Queries follow [`queryRenderedFeatures` of GL JS](https://maplibre.org/maplibre-gl-js/docs/API/classes/Map/#queryrenderedfeatures).

- **Circles** use the evaluated radius, stroke and translation.
- **Fills** use their outlines and holes. A mask keeps buffered polygons in their own tile.
- **Lines** use the [centerline rule of GL JS](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/style/style_layer/line_style_layer.ts#L89-L123). Ends and joins are round whatever the style says, and the gaps between dashes can be picked. On a globe the distance is measured in CSS pixels, so near the horizon it can reach beyond the drawn stroke.
- **Symbols** use the [collision boxes](https://github.com/maplibre/maplibre-gl-js/blob/af818e1b7628f6282aae95a921f033f2a89af543/src/symbol/collision_index.ts#L376-L431) of the accepted placement. A new label can be picked at the start of its fade, and a displaced one stops taking hits.

Visibility, filters and zoom decide what can be hit. Opacity does not, so a fill with `fill-opacity: 0` stays selectable. Hits from different layers and tile fragments stay separate, while repeated world copies of one hit collapse. Each occurrence has a UI key even when the feature has no ID. Returned geometry has the precision of the tile. Use the ID to look up the original record. See the [comparisons](measurements/map-session/README.md).

## Camera and time

A gesture or animation proposes a view and the session draws only submitted views. The host may constrain or reject a proposal before the next draw. A delayed decision leaves the last accepted view in force. Explicit and omitted camera defaults compare as equal, so a drag of zero distance keeps the revision.

Keep one [motion controller](../README.md#animate-a-web-mercator-camera) per map. Each sample uses the time since the start, so skipping a frame leaves the path intact. A valid command replaces the previous one and an invalid command leaves it running. Call the controller's `cancel()` before a resize, a new drag or an external view change, and `sample.isCurrent()` after a delayed decision.

A paint transition starts at the first render that samples the changed target. A submission superseded before that never starts one. To replay an animation, repeat the initial state, applied changes, resource arrivals and render times in order, including renders that never reached the screen.

## Selections

Submit the complete selection each time. The session sends only the difference from the last selection applied to the same renderer, and all of it to a new one. The state of a changed feature is replaced as a whole. See the [transfer measurements](measurements/map-session/feature-state.md).
