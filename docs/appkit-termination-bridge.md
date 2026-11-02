# AppKit termination bridge

## Ownership boundary

`tools/appkit-bridge` is an in-process Swift dynamic library. It owns the `NSApplicationDelegate` lifecycle for normal application termination. `src/native_termination.rs` keeps cleanup ownership, supervisor and job snapshots, the eight-second cleanup deadline, the nine-second fallback deadline, generation tracking, late-result rejection and failure reporting. Rust contains no Objective-C runtime calls for termination.

The package builds `libPropheseeAppKitBridge.dylib`. `nix/application.nix` signs it and installs it at `Contents/Frameworks/libPropheseeAppKitBridge.dylib`. The `prophesee-gpui` executable stores `@rpath/libPropheseeAppKitBridge.dylib` and has the rpath entries `@executable_path/../Frameworks` and the build-time artifact directory used by tests and development builds.

## Delegate coexistence

`ApplicationTerminationProxy` is an `NSObject` and `NSApplicationDelegate`. Installation refuses when the existing delegate already implements `applicationShouldTerminate:`. Otherwise it retains GPUI's existing delegate, replaces the application delegate with the proxy, and returns `PROPHESEE_APPKIT_INSTALL_INSTALLED`. The proxy implements `applicationShouldTerminate` and forwards every other selector through `responds(to:)` and `forwardingTarget(for:)`. This preserves `applicationWillTerminate`, menu validation, dock menu, reopen, URL opening and notification callbacks on GPUI's delegate.

The proxy calls the Rust start callback and maps the returned `PROPHESEE_APPKIT_TERMINATION_*` decision to `.terminateCancel`, `.terminateNow` or `.terminateLater`. A deferred request sets an AppKit reply expectation. `TerminationBridge.reply(terminal:)` accepts at most one reply for that expectation, so a duplicate or late reply cannot raise an AppKit exception. Rust is the only component that decides the boolean.

## C ABI

`tools/appkit-bridge/Sources/PropheseeAppKitContract/include/PropheseeAppKitContract.h` is the single source for every exported status code, termination decision and USB event. The Swift target imports `PropheseeAppKitContract`; `src/native_termination.rs` declares `appkit_contract` from `tools/appkit-bridge/rust/appkit_contract.rs`, which reads the same header at compile time. Neither language repeats the numeric literals.

The exported functions are checked with `nm -gU`:

```c
int32_t prophesee_appkit_install_termination_bridge(
    int32_t (*start)(void),
    void (*wake)(void)
);
int32_t prophesee_appkit_reply_termination(int32_t terminal);
int32_t prophesee_appkit_schedule_termination_wake(uint64_t delay_milliseconds);
int32_t prophesee_appkit_install_usb_watcher(void (*event)(int32_t));
int32_t prophesee_appkit_remove_usb_watcher(void);
```

The header groups the contract as `PROPHESEE_APPKIT_INSTALL_*` installation status, `PROPHESEE_APPKIT_REPLY_*` reply status, `PROPHESEE_APPKIT_WAKE_*` wake status, `PROPHESEE_APPKIT_USB_INSTALL_*` and `PROPHESEE_APPKIT_USB_REMOVE_*` watcher status, `PROPHESEE_APPKIT_USB_EVENT_*` callback events and `PROPHESEE_APPKIT_DISPLAY_*` display status. Installation leaves the existing delegate untouched on every failure.

Rust exports two C callbacks. `termination_request` returns the decision code without touching AppKit. `termination_wake` runs on the main thread, applies a completion result or the expired fallback deadline, and then calls the reply function after releasing the thread-local hook borrow.

## Threading and run loop

The start callback and reply run on the AppKit main thread. The background cleanup future stores its result under a mutex and calls the wake scheduler from the executor thread. For an immediate wake, the Swift bridge posts through `RunLoop.main.perform(inModes: [.common, .modalPanel])` and then `performSelector` in the same modes. The nine-second fallback uses a non-repeating `Timer` added to both common and modal panel modes. If the fallback wake arrives before the Rust deadline, Rust reschedules the remaining interval instead of leaving AppKit waiting. The Swift tests run the main run loop in `.default` and `.modalPanel` and confirm immediate and delayed wake delivery.

## Rust state machine

`TerminationPhase` is `Ready`, `Waiting { deadline, generation }` or `Approved`.

- `Ready` starts cleanup, suspends job admission, records a new generation and schedules the fallback wake.
- A repeat request during `Waiting` defers again while the deadline is live.
- A repeat request after the deadline expires the wait, reports cancellation, reopens admission and cancels the new request.
- A completion with the current generation is applied once. A terminal completion moves to `Approved`; a non-terminal completion returns to `Ready` and reopens admission.
- A completion with an older generation is discarded. If the current wait has also expired, the same wake applies the deadline cancellation instead of consuming the wake.
- `Approved` answers later termination requests with approval and never sends a second reply.

## Verification

Swift package:

```sh
env -u ZSTD_SYS_USE_PKG_CONFIG nix develop --command just swift-build
env -u ZSTD_SYS_USE_PKG_CONFIG nix develop --command just swift-test
```

The bridge suite covers delegate replacement, retained forwarding, start-decision mapping, conflict refusal, single-reply enforcement, unhandled-selector rejection and common/modal wake delivery. The `contractValuesMatchTheRustBridge` Swift test and the `termination_contract_matches_the_swift_bridge` Rust test assert the canonical values consumed by both languages, so a divergent value fails the owning suite.

Focused Rust tests:

```sh
env -u ZSTD_SYS_USE_PKG_CONFIG nix develop --command just rust-test 'test(native_termination) | test(native_usb) | test(display_capabilities)'
```

They cover the slow MCAP flush with child reaping, retained finalization failure, the eight-second cleanup deadline and admission reopening, the nine-second fallback reply, late-result rejection, stale-completion handling, the main-thread installation guard and the shared contract values.

Packaging checks are in `flake.nix` and `nix/application.nix`: the `appkit-bridge` derivation builds and tests the library, the Rust application depends on the artifact, the bundle contains and signs `Contents/Frameworks/libPropheseeAppKitBridge.dylib`, and `bundleCheck` asserts the install name, executable dependency and executable rpath.
