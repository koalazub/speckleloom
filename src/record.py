#!/usr/bin/env python3
"""Record Prophesee EVK4 / EVK3 HD events using neuromorphic-drivers.

Raw output is headerless EVT3 packet bytes, not an SDK-validated container.
"""

import argparse
import pathlib
import signal
import sys
import time

import neuromorphic_drivers as nd


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "output", nargs="?", default="capture", help="output path without extension"
    )
    parser.add_argument("--duration", type=float, default=None)
    parser.add_argument("--npz", action="store_true")
    parser.add_argument("--serial", default=None)
    args = parser.parse_args()
    print("Connected devices:")
    nd.print_device_list()
    if not nd.list_devices():
        print("No event camera detected.", file=sys.stderr)
        return 1
    out = pathlib.Path(args.output).with_suffix(".npz" if args.npz else ".raw")
    out.parent.mkdir(parents=True, exist_ok=True)
    stop = {"flag": False}
    signal.signal(signal.SIGINT, lambda *_: stop.update(flag=True))
    signal.signal(signal.SIGTERM, lambda *_: stop.update(flag=True))
    started = time.monotonic()
    print(f"Recording to {out} ...", flush=True)
    if args.npz:
        import numpy as np

        polarity, trigger = [], []
        with nd.open(serial=args.serial, iterator_timeout=0.25) as device:
            for _status, packet in device:
                if packet.polarity_events is not None:
                    polarity.append(packet.polarity_events)
                if packet.trigger_events is not None:
                    trigger.append(packet.trigger_events)
                if stop["flag"] or (
                    args.duration and time.monotonic() - started >= args.duration
                ):
                    break
        events = (
            np.concatenate(polarity)
            if polarity
            else np.empty(
                0, dtype=[("t", "<u8"), ("x", "<u2"), ("y", "<u2"), ("on", "?")]
            )
        )
        triggers = (
            np.concatenate(trigger)
            if trigger
            else np.empty(0, dtype=[("t", "<u8"), ("id", "<u1"), ("rising", "?")])
        )
        np.savez_compressed(out, polarity_events=events, trigger_events=triggers)
        print(f"{len(events)} events over {time.monotonic() - started:.2f}s -> {out}")
    else:
        total = 0
        with (
            nd.open(serial=args.serial, raw=True, iterator_timeout=0.25) as device,
            out.open("wb") as handle,
        ):
            for _status, packet in device:
                handle.write(packet)
                total += len(packet)
                if stop["flag"] or (
                    args.duration and time.monotonic() - started >= args.duration
                ):
                    break
        elapsed = time.monotonic() - started
        print(
            f"{total} bytes over {elapsed:.2f}s ({total / elapsed / 1e6:.2f} MB/s) -> {out}"
        )
    if stop["flag"]:
        print("stopped")
    return 0


if __name__ == "__main__":
    sys.exit(main())
