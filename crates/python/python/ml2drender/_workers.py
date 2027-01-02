"""Exclusive native draws and shared resource requests for each asyncio event loop."""

from __future__ import annotations

import asyncio
import functools
import threading
import time
from collections.abc import Awaitable, Callable, Coroutine
from dataclasses import dataclass
from typing import Any, Generic, Literal, NamedTuple, TypeVar

import httpx

from . import _native

Loader = Callable[[str], Awaitable[bytes | None]]
TileRetention = Literal["lru", "parent", "none"]


@dataclass(frozen=True)
class ResourceFailure:
    """A resource that arrived but could not be read, such as an HTML page served instead of a tile.

    ``message`` says what was wrong, with the URL.
    """

    url: str
    kind: Literal["vector", "raster", "raster-dem", "tilejson", "geojson", "image", "sprite", "glyphs"]
    message: str


OnResourceError = Callable[[ResourceFailure], object]


class _CoreView(NamedTuple):
    """A Mercator camera, checked, as ``_native.Renderer.set_view`` takes it; ``tiled`` for a tile of the grid."""

    lng: float
    lat: float
    zoom: float
    bearing: float
    width: int
    height: int
    pixel_ratio: float
    margin: int
    tiled: bool
    pitch: float


class _CoreBox(NamedTuple):
    """A box of a CRS (PROJJSON text) turned around its center by ``bearing``, checked, as
    ``_native.Renderer.set_projected_view`` takes it."""

    projjson: str
    bbox: tuple[float, float, float, float]
    bearing: float
    width: int
    height: int
    pixel_ratio: float
    margin: int
    tiled: bool


class _CoreState(NamedTuple):
    """Serialized per-render state overrides (None restores defaults / clears)."""

    global_state: str | None
    feature_state: str | None


# Zero-TTL draws share a core while they overlap. Bound the tiles retained by any one core.
_OVERLAP_RENDERS = 16
# Limit bytes waiting for a slower worker to discover the same URLs.
_HANDOFF_BYTES = 1 << 20
_HANDOFF_URLS = 128
_T = TypeVar("_T")


class _Drawn(NamedTuple):
    data: bytes
    attributions: list[tuple[str, str]]
    encoded: bool = False  # ``data`` is a finished image file instead of pixels.


class RenderPool:
    """Only idle cores can move between loops. Tasks, locks and clients stay on their loop."""

    def __init__(
        self,
        style: str | _native.CompiledStyle,
        load: Loader | None,
        ttl: float,
        tiles: TileRetention,
        max_workers: int,
        on_resource_error: OnResourceError | None,
        gl_js_line_breaks: bool,
    ) -> None:
        self._style = style
        self._load = load
        self._ttl = ttl
        self._tiles = tiles
        self._max_workers = max_workers
        self._on_resource_error = on_resource_error
        self._gl_js_line_breaks = gl_js_line_breaks
        self._lock = threading.Lock()
        self._active: dict[asyncio.AbstractEventLoop, _Batch] = {}
        self._idle: list[_Slot] = []
        self._closed = False

    def close(self) -> None:
        with self._lock:
            self._closed = True
            self._idle.clear()

    async def run(
        self,
        view: _CoreView | _CoreBox,
        source: str | None,
        state: _CoreState | None = None,
        still: int | None = None,
    ) -> _Drawn:
        """``still`` asks for a file, see ``_native.Renderer.render_still``."""
        loop = asyncio.get_running_loop()
        with self._lock:
            if self._closed:
                raise RuntimeError("renderer is closed")
            batch = self._active.get(loop)
            if batch is None:
                batch = self._active[loop] = _Batch(self._idle, self._max_workers, self._load, self._on_resource_error)
                self._idle = []
        worker = batch.acquire()
        try:
            return await self._run_in_loop(batch, worker, view, source, state, still)
        finally:
            if batch.release(worker):
                idle = batch.idle(self._ttl)
                with self._lock:
                    del self._active[loop]
                    if idle and not self._closed:
                        self._idle = idle
                if batch.client is not None:
                    await batch.client.aclose()

    def _step(
        self,
        slot: _Slot,
        view: _CoreView | _CoreBox,
        source: str | None,
        state: _CoreState | None,
        still: int | None,
        ticket: int,
        oldest: int,
    ) -> list[str] | _Drawn:
        """One exclusive core operation from restoring the view through needs or the final draw."""
        if slot.native is None:
            slot.native = _native.Renderer(self._style)
            if self._ttl == 0 or self._tiles != "lru":
                slot.native.set_keep_buckets(False)
            if self._gl_js_line_breaks:
                slot.native.set_gl_js_line_breaks(True)
        native = slot.native
        if isinstance(view, _CoreBox):
            native.set_projected_view(*view)
        else:
            native.set_view(*view)
        g_state = None if state is None else state.global_state
        f_state = None if state is None else state.feature_state
        if slot.global_state != g_state:
            native.set_global_state(g_state)
            slot.global_state = g_state
        if slot.feature_state != f_state:
            native.set_feature_states(f_state)
            slot.feature_state = f_state
        native.set_export_source(source)
        native.set_ticket(ticket)
        urls = native.needs()
        if urls:
            return urls
        while slot.ended:
            native.end_ticket(slot.ended.pop())
        if source is not None:
            return _Drawn(native.export_tile(oldest), [])
        if still is not None:
            data, encoded = native.render_still(oldest, still)
            return _Drawn(data, [], encoded)
        return _Drawn(native.render(oldest), native.attributions())

    async def _run_in_loop(
        self,
        batch: _Batch,
        worker: _Worker,
        view: _CoreView | _CoreBox,
        source: str | None,
        state: _CoreState | None,
        still: int | None,
    ) -> _Drawn:
        slot = worker.acquire(self._ttl)
        slot.uses += 1
        ticket = slot.uses
        slot.tickets[ticket] = None
        try:
            for round in range(33):
                # The oldest live ticket keeps data for other views during their resource waits.
                oldest = next(iter(slot.tickets))
                step = functools.partial(self._step, slot, view, source, state, still, ticket, oldest)
                result = await worker.call(slot, step)
                if isinstance(result, _Drawn):
                    return result
                if round == 32:
                    break
                await batch.provide(worker, slot, ticket, result)
            raise RuntimeError("resource requests did not settle")
        finally:
            del slot.tickets[ticket]
            # A worker thread may be using the core now, so the next draw passes it on.
            if slot.tickets:
                slot.ended.append(ticket)
            await worker.release(slot, self._ttl, self._tiles)


class _Worker:
    """One core at a time. Its loop owns the queue and the pool owns the threads."""

    def __init__(self, current: _Slot | None, offload: bool) -> None:
        self.current = current
        self.active = 0
        self.lock = asyncio.Lock() if offload else None

    def acquire(self, ttl: float) -> _Slot:
        now = time.monotonic()
        slot = self.current
        if slot is None or slot.failed or (slot.uses >= _OVERLAP_RENDERS if ttl == 0 else now - slot.created_at >= ttl):
            slot = self.current = _Slot(now)
        return slot

    async def release(self, slot: _Slot, ttl: float, tiles: TileRetention) -> None:
        if self.current is not slot:
            return
        if slot.failed or (not slot.tickets and ttl == 0):
            self.current = None
        elif not slot.tickets and tiles != "lru" and slot.native is not None:
            await self.call(slot, functools.partial(slot.native.trim_tiles, tiles == "parent"))

    async def call(self, slot: _Slot, operation: Callable[[], _T]) -> _T:
        if self.lock is None:
            return self._execute(slot, operation)
        async with self.lock:
            future = asyncio.get_running_loop().run_in_executor(None, self._execute, slot, operation)
            # A running executor job cannot be stopped. Keep exclusive access until it finishes,
            # even if a task is cancelled repeatedly, then propagate cancellation.
            try:
                return await asyncio.shield(future)
            except asyncio.CancelledError:
                while not future.done():
                    try:
                        await asyncio.wait((future,))
                    except asyncio.CancelledError:
                        continue
                if not future.cancelled():
                    future.exception()
                raise

    @staticmethod
    def _execute(slot: _Slot, operation: Callable[[], _T]) -> _T:
        try:
            return operation()
        except BaseException:
            # Retire the core for later draws. Overlapping draws can still finish.
            slot.failed = True
            raise


class _Batch:
    """Renders overlapping on one event loop, possibly across a cache expiry."""

    def __init__(
        self, idle: list[_Slot], limit: int, load: Loader | None, on_resource_error: OnResourceError | None
    ) -> None:
        self.limit = limit
        self.workers = [_Worker(slot, bool(limit)) for slot in idle]
        self.client: httpx.AsyncClient | None = None
        self.load = load
        self.on_resource_error = on_resource_error
        self.downloads: dict[str, _Request[bytes | None]] = {}
        self._handoff: dict[str, bytes | None] = {}
        self._size = 0

    def acquire(self) -> _Worker:
        # Only draws already in progress may consume a completed download.
        self._handoff.clear()
        self._size = 0
        worker = min(self.workers, key=lambda w: w.active, default=None)
        if worker is None or (worker.active and len(self.workers) < self.limit):
            worker = _Worker(None, bool(self.limit))
            self.workers.append(worker)
        worker.active += 1
        return worker

    def release(self, worker: _Worker) -> bool:
        worker.active -= 1
        return not any(w.active for w in self.workers)

    def idle(self, ttl: float) -> list[_Slot]:
        now = time.monotonic()
        return [
            slot
            for w in self.workers
            if (slot := w.current) is not None and not slot.failed and not slot.pending and now - slot.created_at < ttl
        ]

    async def _load(self, url: str) -> bytes | None:
        if self.load is not None:
            return await self.load(url)
        if self.client is None:
            self.client = httpx.AsyncClient(follow_redirects=True)
        response = await self.client.get(url)
        if response.status_code == 404:
            return None
        response.raise_for_status()
        return response.content

    async def _download(self, url: str) -> bytes | None:
        # With a fast loader one core can finish providing a tile before another
        # even returns from needs(). Keep a bounded handoff for those draws.
        if url in self._handoff:
            return self._handoff[url]
        request = self.downloads[url]
        data = await self._load(url)
        size = len(data) if data is not None else 0
        if (
            request.waiters
            and len(self._handoff) < _HANDOFF_URLS
            and self._size + size <= _HANDOFF_BYTES
            and sum(w.active > 0 for w in self.workers) > 1
        ):
            self._handoff[url] = data
            self._size += size
        return data

    async def provide(self, worker: _Worker, slot: _Slot, ticket: int, urls: list[str]) -> None:
        """Download once per loop and provide once per core using the latest interested ticket."""

        async def complete(url: str) -> None:
            request = slot.pending[url]
            # Keep a fast load shared until the last core has consumed its bytes.
            # With one worker the per-core request already covers the download.
            download = _join(self.downloads, url, self._download) if self.limit > 1 else None
            try:
                data = await asyncio.shield(download.task) if download is not None else await self._load(url)
                # A loader may swallow cancellation after its last waiter has left.
                if not request.waiters:
                    return

                def deliver() -> list[tuple[str, str, str]]:
                    assert slot.native is not None
                    slot.native.set_ticket(request.ticket)
                    return slot.native.provide(url, data)

                failures = await worker.call(slot, deliver)
                if self.on_resource_error is not None:
                    # On the event loop. An exception fails the renders waiting for this resource.
                    for failure in failures:
                        self.on_resource_error(ResourceFailure(*failure))
            finally:
                # The core may need the URL again for another tile: that is a new request.
                if slot.pending.get(url) is request:
                    del slot.pending[url]
                if download is not None:
                    await _release(self.downloads, [download])

        loads = []
        try:
            for url in urls:
                loads.append(_join(slot.pending, url, complete, ticket))
            # wait leaves other draws' loads running on cancellation or a sibling's failure.
            done, _ = await asyncio.wait([s.task for s in loads], return_when=asyncio.FIRST_EXCEPTION)
            for task in done:
                task.result()
        finally:
            await _release(slot.pending, loads)


class _Request(Generic[_T]):
    def __init__(self, url: str, ticket: int) -> None:
        self.url = url
        self.ticket = ticket
        self.waiters = 1
        self.task: asyncio.Task[_T]


def _join(
    pending: dict[str, _Request[_T]], url: str, start: Callable[[str], Coroutine[Any, Any, _T]], ticket: int = 0
) -> _Request[_T]:
    """Share a download or a delivery only while it is in flight."""
    existing = pending.get(url)
    if existing is not None:
        existing.ticket = max(existing.ticket, ticket)
        existing.waiters += 1
        return existing

    # An eager task factory may finish the operation inside create_task().
    request: _Request[_T] = _Request(url, ticket)
    pending[url] = request
    coro = start(url)
    try:
        request.task = asyncio.create_task(coro)
    except BaseException:
        coro.close()
        del pending[url]
        raise
    return request


async def _release(pending: dict[str, _Request[_T]], requests: list[_Request[_T]]) -> None:
    abandoned = []
    for request in requests:
        request.waiters -= 1
        if not request.waiters:
            if pending.get(request.url) is request:
                del pending[request.url]
            if not request.task.done():
                request.task.cancel()
                abandoned.append(request.task)
            elif not request.task.cancelled():
                # Also observe failures that raced with cancellation of the last waiter.
                request.task.exception()
    if abandoned:
        await asyncio.gather(*abandoned, return_exceptions=True)


class _Slot:
    """A core and the loads in flight for it."""

    def __init__(self, created_at: float) -> None:
        self.native: _native.Renderer | None = None
        self.failed = False
        self.created_at = created_at
        # Ordered tickets belong to this core and keep increasing across handoffs.
        self.tickets: dict[int, None] = {}
        # Tickets of finished draws that the core has not been told about.
        self.ended: list[int] = []
        self.uses = 0
        self.pending: dict[str, _Request[None]] = {}
        self.global_state: str | None = None
        self.feature_state: str | None = None
