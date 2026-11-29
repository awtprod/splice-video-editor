Results behind `docs/native/ui-toolkit-spike.md`, one JSON per run: `<toolkit>-<display>-<gpu>-<clips>[-rN|-fifo|-fullcopy].json`.

- `x11-lvp`: Xvfb with lavapipe (software rendering).
- `wl-lvp`: weston (x11 backend, pixman) nested in Xvfb, lavapipe client (software rendering).
- `wl-intel`: weston (x11 backend, GL) nested in Xvfb, the spike rendering on an Intel UHD 630 (hardware); 60 Hz.
- `-r2`, `-r3`: repeats; `-fifo`: egui with vsync; `-fullcopy`: GPUI also reading back the full 4K float frame.

GPUI's `work_ms` comes from its `ZED_MEASUREMENTS` output, merged with `../merge.py`. `tables.md` is the summary the doc quotes.
