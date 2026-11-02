# REA investigation: Prophesee recording and device behavior

## Scope and evidence boundary

This is a local, read-only investigation. The project contained no `AGENTS.md`/`agent.md` instruction files at its root or in the searched scope. No application code, build environment, README, tests, launch scripts, or GUI-worker status was changed. No camera or hardware access was attempted. No binary or analysis result was uploaded.

No Prophesee Studio/Metavision SDK artifact was located in bounded searches of the project and Downloads, or in the initial bounded checks of `/Applications`, Homebrew Caskroom, and REA-related cached package paths. Therefore there is no proprietary binary observation, hash, symbol, function, or command result to report. The REA validation below used `/usr/bin/true`, an OS-supplied Mach-O, and says nothing about Prophesee's proprietary applications.

## REA installation and provider verification

Reused the local offline npm state. No install, setup, MCP registration, client configuration, or agent discovery/registration was run.

Commands and observed results:

- `npx --offline --yes rea-agents@5.0.0 --version` -> `5.0.0`.
- `nu --version` -> `0.116.1`.
- `npx --offline --yes rea-agents@5.0.0 providers --format json` -> provider list includes `ghidra`, `hopper`, `ida`, `native-macos`, `rea-artifact-graph` v1 and `rea-dotnet-static` v1. Listing is not proof each adapter is available.
- `npx --offline --yes rea-agents@5.0.0 doctor --provider ghidra --json` -> exit 1; scoped report says Node 24.21.0 healthy, host macOS 27.2 healthy, Ghidra unavailable because `GHIDRA_INSTALL_DIR` is unset. Informational Hopper check reports no installed engine/launcher. IDA registration is absent. Doctor also reports unrelated existing skill/client drift; no repair was attempted.
- `npx --offline --yes rea-agents@5.0.0 inspect-artifact /usr/bin/true --format md` -> completed through `rea-artifact-graph` v1. REA Evidence ID `ev_41e5c53d97a7762fae122f97bd0227f061a96657944f4828a59e6f4645edd867`; target SHA-256 `4a95934748fcf5bae43faa55cc5207825b42bef8ca0aa60ed8bf31d8ab0f49d9`; format `mach-o-universal`; analysis operation `inspect_artifact`. It generated an inventory and bounded next probe (`open_binary`), not native disassembly/decompilation.

Upstream REA docs describe Ghidra support as bring-your-own and release-specific. Current installation guidance has platform constraints; the released Ghidra path inspected here requires an exact Ghidra/JDK combination and its host matrix is narrower than macOS in the provider evaluation. On this machine doctor's authoritative result is unconfigured; no Ghidra/Hopper license was acquired or bypassed. I did not treat static inventory as a native analysis provider operation.

Upstream REA references: [README](https://github.com/morluto/rea), [installation and setup](https://github.com/morluto/rea/blob/main/docs/installation.md), [provider evaluation](https://github.com/morluto/rea/blob/main/docs/provider-evaluation.md), [get started](https://morluto.github.io/rea/get-started/). These are upstream docs and may move; the local observations above are from pinned 5.0.0.

## Prophesee software artifact inventory and access

| Scope searched | Result |
|---|---|
| Project tree, bounded product/archive extensions | No Prophesee, Metavision, EVK, installer, or library hits |
| Downloads, bounded Prophesee/Metavision/EVK names | No hits |
| `/Applications`, Homebrew Caskroom, REA-related cache paths (initial bounded checks) | No matching Prophesee/Metavision app or Ghidra/Hopper package hit |
| Artifact metadata, format, architecture, hash, provenance/license | Not applicable: no candidate artifact found; no untrusted installer was executed |

The official Metavision 5.3.1 installation pages report that the proprietary SDK is available to owners of qualifying Prophesee USB EVKs purchased after 2024-10-07 or holders of a Metavision SDK PRO license. The package and Windows installer downloads are hosted in Prophesee JFrog Artifactory and require a Prophesee Microsoft Entra ID account, SAML SSO access, and an Artifactory identity token. That entitlement/authorization is the concrete prerequisite; no credentials or tokens were sought or handled here. The official page does not establish that this machine/user has the entitlement. There is no publicly accessible SDK binary to inspect from the sources checked.

Official sources: [installation index](https://docs.prophesee.ai/stable/installation/index.html), [Linux package installation](https://docs.prophesee.ai/stable/installation/linux.html), [Windows installer](https://docs.prophesee.ai/stable/installation/windows.html). The current docs list Ubuntu 22.04/24.04 x64 and Windows 11 x64 for the current SDK; they do not list macOS as a supported packaged SDK host. That is not evidence that a binary can or cannot be made portable by some other means.

## Public implementations and behavior comparison

The evidence here is documentation-level/public-source scope, not an inspection of installed Prophesee SDK binaries.

| Area | OpenEB / Metavision public material | neuromorphic-drivers public material | What remains unverified for proprietary Studio/SDK |
|---|---|---|---|
| Recording read/metadata | OpenEB README identifies camera plugins that stream from Prophesee cameras and read event recordings. Metavision Event I/O docs specify `EventsIterator(input_path, start_ts, mode, delta_t, n_events, max_duration, relative_timestamps)`, supporting RAW, DAT, HDF5, or camera inputs. `start_ts`/slice units are microseconds; time/event/mixed slicing is documented. `get_size()` returns height/width, possibly unknown; external trigger events can be queried from data loaded so far. | The project focuses on live USB camera interaction and event packets, rather than Metavision file-reading compatibility. | Exact proprietary recording metadata schema, sidecar/codec variants, Studio project/session format, timestamp edge cases, and compatibility behavior need a legitimate sample artifact. |
| Camera access / configuration | OpenEB describes HAL as the hardware abstraction layer and Stream as higher-level access, and publishes Prophesee camera plugins. Docs say third-party camera plugins are loaded through `MV_HAL_PLUGIN_PATH`. | README describes its own USB protocol implementation and no dependency on Metavision/libcaer/dv-processing. Device protocols named `prophesee_evk4` and `prophesee_evk3_hd`; public protocol surface includes device context management, event iteration, `properties`, `serial`, `chip_firmware_configuration`, `speed`, and `update_configuration`. | Not established: exact proprietary transport, initialization sequence, access conflict behavior, Studio control labels/defaults, firmware gates, or hidden device features. |
| Device functions | OpenEB README assigns device operation to HAL and plugin modules; the public docs distinguish live camera use from recorded file input. | Its public device support table lists EVK4 and EVK3 HD. The EVK4 feature table documents ROI and external sync, event-rate limiter, temperature and illuminance support; EVK3 HD has a narrower documented subset. Device API includes `update_configuration`; EVK4 docs describe rate limiting with `reference_period_us` and `maximum_events_per_period`. These are neuromorphic-drivers' documented implementation details, not claims about identical SDK internals. | Whether Studio exposes or interprets these same controls, and whether SDK firmware/driver behavior matches this independent implementation, is unknown without controlled observations or binaries. |
| Buffering / loss | The cited OpenEB overview establishes event streaming modules but does not quantify a buffering/loss policy. | README explains separate USB-read and processing paths with a ring buffer; short bursts are absorbed, sustained high rates can fill it and force drops. Public protocol includes `backlog`, `clear_backlog(until)`, and `overflow`. | SDK/Studio queue sizing, visible drop warnings, persistence semantics and behavior at sustained rates remain unknown. |

Sources: [OpenEB README](https://github.com/prophesee-ai/openeb); [Metavision Event I/O API](https://docs.prophesee.ai/stable/api/python/core/event_io.html); [neuromorphic-drivers repository](https://github.com/neuromorphicsystems/neuromorphic-drivers); public device protocol definitions [EVK4](https://github.com/neuromorphicsystems/neuromorphic-rs/blob/HEAD/python/python/neuromorphic_drivers/generated/devices/prophesee_evk4.py) and [EVK3 HD](https://github.com/neuromorphicsystems/neuromorphic-rs/blob/HEAD/python/python/neuromorphic_drivers/generated/devices/prophesee_evk3_hd.py). The last sources document an independent driver; do not attribute its functions to proprietary code.

## Findings and implementation boundary

1. There is a working pinned REA 5.0.0 local CLI and a completed, real artifact-graph provider operation on an OS Mach-O. The successful operation validates only REA's local artifact inventory path.
2. There is no native disassembler configured on this host. No native function/symbol investigation occurred.
3. No authorized Prophesee artifact was found in the bounded locations, and official proprietary SDK distribution requires account entitlement and authenticated Artifactory access. Proprietary behavior analysis is therefore unperformed, rather than inferred from OpenEB or the independent driver.
4. OpenEB is a suitable distributable base for file replay/event parsing and its open camera plugins where their documented OS/hardware support fits. neuromorphic-drivers is a separate potential device-access implementation with public configuration and buffering surfaces. Neither source proves proprietary Studio feature parity.
5. No application implementation or test is proposed from proprietary pseudocode because there is no such evidence. A GUI integration handoff should use documented OpenEB APIs or independently documented driver APIs only, and keep support/format limitations explicit. No changes were made for the GUI worker.

## Reproduction and next evidence needed

The local REA operation is reproducible with the pinned command listed above. To resume the proprietary lane, an entitled, legitimately obtained Metavision installer or installed product tree is required. Keep the artifact local; record SHA-256, file/container metadata, license/provenance, format and architecture first; then use REA's read-only inventory and native provider on the exact artifact, retaining command output and provider version. No decompiler pseudocode should be described as original source or as proof of macOS recompilation/portability.
