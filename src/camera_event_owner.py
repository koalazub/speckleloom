from __future__ import annotations

import queue
import threading
import time
from dataclasses import dataclass

from configuration import ConfigurationState
from device_controls import ConfigurationTicketResult, NativeConfigurationStatus

MAX_CONFIGURATION_WAITERS = 64
CAMERA_READ_INTERRUPTED = object()


class CameraCapabilityError(RuntimeError):
    pass


@dataclass(frozen=True)
class ConfigurationCompletion:
    ticket: int
    state: str | None
    error: str | None
    request_state: ConfigurationState
    waiter_cancelled: bool = False

    def ticket_result(self) -> ConfigurationTicketResult:
        statuses = {
            "queued": NativeConfigurationStatus.QUEUED,
            "applied": NativeConfigurationStatus.APPLIED,
            "superseded": NativeConfigurationStatus.SUPERSEDED,
            "error": NativeConfigurationStatus.ERROR,
        }
        return ConfigurationTicketResult(
            session_generation=self.request_state.session_generation,
            request_id=self.request_state.request_id,
            ticket=self.ticket,
            status=statuses.get(self.state, NativeConfigurationStatus.UNKNOWN),
            error=self.error,
            waiter_cancelled=self.waiter_cancelled,
        )


def completion_outcome(completion: ConfigurationCompletion) -> str:
    if completion.waiter_cancelled:
        return "cancelled"
    if completion.error is not None or completion.state == "error":
        return "error"
    if completion.state == "queued":
        return "queued"
    if completion.state == "applied":
        return "applied"
    if completion.state == "superseded":
        return "superseded"
    return "unavailable"


class BoundedCompletionQueue:
    def __init__(self, capacity: int = MAX_CONFIGURATION_WAITERS):
        if capacity < 1:
            raise ValueError("completion capacity must be positive")
        self._items: queue.Queue[ConfigurationCompletion] = queue.Queue(
            maxsize=capacity
        )

    def publish(self, completion: ConfigurationCompletion) -> None:
        self._items.put(completion)

    def take_all(self) -> tuple[ConfigurationCompletion, ...]:
        items = []
        while True:
            try:
                items.append(self._items.get_nowait())
            except queue.Empty:
                return tuple(items)


class CameraEventOwner:
    def __init__(self, device: object):
        read_handle_factory = getattr(device, "read_cancel_handle", None)
        if not callable(read_handle_factory):
            raise CameraCapabilityError(
                "camera SDK lacks read_cancel_handle; event-driven camera ownership is unavailable"
            )
        self._read_handle = read_handle_factory()
        cancel = getattr(self._read_handle, "cancel", None)
        if not callable(cancel):
            raise CameraCapabilityError(
                "camera SDK read_cancel_handle lacks cancel; event-driven camera ownership is unavailable"
            )
        self._cancel_read = cancel
        self._device = device
        self._completions = BoundedCompletionQueue()
        self._waiter_slots = threading.BoundedSemaphore(MAX_CONFIGURATION_WAITERS)
        self._lifecycle_lock = threading.Lock()
        self._stopping = False
        self._waiters: list[tuple[threading.Thread, object]] = []
        self.latest_ticket: int | None = None

    def wake_read(self) -> None:
        self._cancel_read()

    def read_next(self, iterator: object) -> object:
        try:
            return next(iterator)
        except InterruptedError:
            return CAMERA_READ_INTERRUPTED

    def update_configuration(
        self,
        configuration: object,
        request_state: ConfigurationState,
    ) -> int:
        submit = getattr(self._device, "update_configuration_ticket", None)
        if not callable(submit):
            raise CameraCapabilityError(
                "camera SDK lacks update_configuration_ticket; configuration completion is unavailable"
            )
        with self._lifecycle_lock:
            if self._stopping:
                raise CameraCapabilityError("camera configuration owner is stopping")
            if not self._waiter_slots.acquire(blocking=False):
                raise CameraCapabilityError(
                    "camera configuration waiter capacity is full"
                )
            try:
                ticket = submit(configuration)
                if type(ticket) is not int or ticket < 0:
                    raise CameraCapabilityError(
                        "camera SDK did not provide a valid configuration request ticket"
                    )
                self.latest_ticket = ticket
                return ticket
            except BaseException:
                self._waiter_slots.release()
                raise

    def start_configuration_waiter(
        self, ticket: int, request_state: ConfigurationState
    ) -> None:
        handle_factory = getattr(
            self._device, "configuration_request_wait_handle", None
        )
        if not callable(handle_factory):
            self._waiter_slots.release()
            raise CameraCapabilityError(
                "camera SDK lacks independent configuration request wait handles"
            )
        try:
            with self._lifecycle_lock:
                if self._stopping:
                    raise CameraCapabilityError(
                        "camera configuration owner is stopping"
                    )
                handle = handle_factory(ticket)
                cancel = getattr(handle, "cancel", None)
                wait = getattr(handle, "wait", None)
                if not callable(cancel) or not callable(wait):
                    raise CameraCapabilityError(
                        "camera configuration wait handle lacks wait/cancel"
                    )
                thread = threading.Thread(
                    target=self._wait_configuration,
                    args=(handle, ticket, request_state),
                    name=f"camera-configuration-{ticket}",
                    daemon=False,
                )
                self._waiters.append((thread, handle))
                thread.start()
        except BaseException:
            with self._lifecycle_lock:
                if "thread" in locals():
                    self._waiters = [
                        pair for pair in self._waiters if pair[0] is not thread
                    ]
            self._waiter_slots.release()
            raise

    def _wait_configuration(
        self, handle: object, ticket: int, request_state: ConfigurationState
    ) -> None:
        waiter_cancelled = False
        try:
            outcome = handle.wait()
            if len(outcome) == 3:
                state, error, waiter_cancelled = outcome
            else:
                state, error = outcome
        except BaseException as error:
            state = "queued" if waiter_cancelled else None
            error = f"{type(error).__name__}: {error}"
        completion = ConfigurationCompletion(
            ticket, state, error, request_state, waiter_cancelled
        )
        self._completions.publish(completion)
        self.wake_read()

    def take_completions(self) -> tuple[ConfigurationCompletion, ...]:
        return self._completions.take_all()

    def take_ticket_results(self) -> tuple[ConfigurationTicketResult, ...]:
        completions = self.take_completions()
        results = []
        for completion in completions:
            try:
                results.append(completion.ticket_result())
            finally:
                self.acknowledge_completion(completion)
        with self._lifecycle_lock:
            self._waiters = [pair for pair in self._waiters if pair[0].is_alive()]
        return tuple(results)

    def stop_waiters(
        self, timeout: float = 10.0
    ) -> tuple[bool, tuple[ConfigurationTicketResult, ...]]:
        if timeout < 0:
            raise ValueError("waiter shutdown timeout must be nonnegative")
        deadline = time.monotonic() + timeout
        with self._lifecycle_lock:
            self._stopping = True
            waiters = tuple(self._waiters)
        for _thread, handle in waiters:
            try:
                handle.cancel()
            except Exception:
                pass
        for thread, _handle in waiters:
            thread.join(max(0.0, deadline - time.monotonic()))
        if any(thread.is_alive() for thread, _handle in waiters):
            return False, ()
        return True, self.take_ticket_results()

    def acknowledge_completion(self, completion: ConfigurationCompletion) -> None:
        self._waiter_slots.release()
