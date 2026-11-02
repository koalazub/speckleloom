# Interface design decisions

The capture window puts the event preview first. A compact fixed toolbar keeps source identity, session state, source selection, and one primary action together. Idle mode selects Camera or Synthetic demo without starting either. Connect camera remains available so a stale discovery result cannot prevent a deliberate connection attempt. Synthetic mode is visibly named as a demo and does not imply camera availability. During capture the primary action becomes Stop preview, then disabled Flushing… while output closes. Successful starts synchronize the source selector across buttons, menus and the test probe. Replay has its own Replaying/Replay finished status and Stop replay action, without implying that a file was recorded or saved.

Setup stays beside the preview at widths of 960 points and above. On narrower windows it follows the preview, so the 640 × 480 minimum still opens on the event image rather than a long control panel. Preview height scales with the viewport and stays between 160 and 420 points. Pause preview does not stop capture. Event polarity and sensor dimensions have compact labels. Session metrics and actionable status sit after the preview.

Replay and destination selection are secondary actions in Setup. Device refresh sits next to device details. Diagnostics remain available through the existing Copy diagnostics menu command rather than repeated technical prose in the main view.

Replay's More tools disclosure groups Rerun controls separately from array and clip export. Rerun has one compact opening/link status, Open in Rerun, Open selection, Link playback and Details. Sampling remains visible in a short coverage line. Source paths, exact interval bounds, display limits and diagnostic output appear only in Details; opening failures remain visible without expanding it. Successful opening does not repeat importer architecture or present a source file as an export destination.

Settings are split into Recording and Preview groups. The destination path shares a row with Change…. Accumulation uses one connected 20 / 50 / 100 ms choice with a selected appearance and a short explanation. Fit preview to window is a separate selected toggle. Existing persistence, live preference application, and Cmd-comma opening remain unchanged. Appearance continues to follow macOS light or dark mode.

The controls are custom GPUI elements. This is a hierarchy and spacing change informed by Apple Human Interface Guidelines, not a claim to use NSToolbar, native segmented controls, or Liquid Glass.

Apple Human Interface Guidelines:

- [Layout](https://developer.apple.com/design/human-interface-guidelines/layout)
- [Toolbars](https://developer.apple.com/design/human-interface-guidelines/toolbars)
- [Settings](https://developer.apple.com/design/human-interface-guidelines/settings)

Implementation note: GPUI element IDs remain available for deterministic interaction checks. Main-window IDs include `capture-toolbar`, `source-camera`, `source-synthetic`, `primary-capture`, `event-image`, `toggle-preview`, `fit-preview`, `refresh-devices`, `choose-folder`, and `open-recording`. Settings IDs include `settings-folder`, `accum-20`, `accum-50`, `accum-100`, and `fit-toggle`.
