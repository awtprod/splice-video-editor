| 10,000 clips, 1440×900 | egui · Intel UHD 630 | GPUI · Intel UHD 630 | egui · lavapipe (software) | GPUI · lavapipe (software) |
|---|---|---|---|---|
| runs (median of) | 3 | 3 | 3 | 3 |
| Zoom sweep: frame ms p50 / p95 / p99 | 16.6 / 20.1 / 25.4 | 16.8 / 25.8 / 33.8 | 10.4 / 25.2 / 34.8 | 16.0 / 16.0 / 16.1 |
| Fast scroll: frame ms p50 / p95 / p99 | 16.8 / 19.3 / 26.9 | 16.6 / 22.7 / 32.8 | 14.4 / 17.1 / 18.8 | 16.0 / 16.0 / 32.0 |
| Drag a clip: frame ms p50 / p95 / p99 | 16.9 / 18.9 / 20.1 | 16.7 / 19.1 / 24.6 | 13.2 / 16.8 / 20.0 | 16.0 / 16.0 / 16.1 |
| Rubber-band 500: frame ms p50 / p95 / p99 | 17.1 / 33.2 / 39.8 | 16.7 / 23.7 / 27.8 | 29.7 / 38.4 / 46.0 | 16.0 / 32.0 / 32.1 |
| Type while viewer plays: frame ms p50 / p95 / p99 | 17.1 / 32.0 / 44.4 | 32.1 / 49.3 / 60.3 | 47.7 / 68.1 / 78.5 | 48.0 / 48.0 / 64.0 |
| Zoom sweep: toolkit CPU per frame, ms p50 / p95 | 1.7 / 7.5 | 5.0 / 9.9 | 4.5 / 7.5 | 7.3 / 10.2 |
| Drag: toolkit CPU per frame, ms p50 / p95 | 2.1 / 6.7 | 4.5 / 6.4 | 4.3 / 5.5 | 9.2 / 11.8 |
| Typing + playback: toolkit CPU per frame, ms p50 / p95 | 7.6 / 19.7 | 19.8 / 32.1 | 17.2 / 25.2 | 31.9 / 38.2 |
| Input-to-present, drag, ms p50 / p95 | 16.9 / 18.9 | 16.7 / 19.1 | 13.2 / 16.8 | 16.0 / 16.0 |
| Viewer playback: frames shown per second | 56.2 | 23.6 | 20.7 | 16.2 |
| CPU during playback (all threads) | 44% | 41% | 612% | 585% |
| Idle CPU: before any input / after typing | 0.0% / 0.0% | 0.0% / 0.0% | 0.0% / 0.0% | 0.3% / 14.0% |
| Viewer copy per frame, ms p50 | 0.0 | 8.3 | 0.0 | 12.6 |
| Memory: resident MB at end | 93 | 122 | 240 | 271 |
| Startup to first frame, ms | 115 | 158 | 68 | 169 |

| Clips (Intel UHD 630) | egui zoom p95 | GPUI zoom p95 | egui scroll p95 | GPUI scroll p95 | egui zoom CPU/frame p50 / p95 | GPUI zoom CPU/frame p50 / p95 | egui RSS | GPUI RSS |
|---|---|---|---|---|---|---|---|---|
| 2,000 | 17.7 | 18.1 | 17.9 | 17.9 | 1.2 / 3.9 | 4.3 / 7.3 | 103 | 118 |
| 10,000 | 18.6 | 25.8 | 17.6 | 21.3 | 1.7 / 7.5 | 5.4 / 9.9 | 93 | 122 |
| 50,000 | 26.1 | 29.2 | 20.9 | 35.9 | 2.7 / 14.9 | 5.4 / 8.7 | 105 | 123 |

egui-wl-lvp-10000 zoom p50/p95 18.2/42.4 drag 18.8/27.1 type 54.7/65.6 play fps 13.3 copy 0.0 idle [0.0, 0.0]
gpui-wl-lvp-10000 zoom p50/p95 17.3/27.7 drag 20.3/35.7 type 44.0/55.2 play fps 18.0 copy 11.6/15.3 idle [0.0, 0.0]
egui-x11-lvp-10000-fifo zoom p50/p95 11.1/24.6 drag 13.6/19.4 type 61.6/77.6 play fps 12.7 copy 0.0 idle [0.0, 0.0]
egui-wl-intel-10000-fifo zoom p50/p95 16.6/17.9 drag 16.6/23.3 type 17.0/22.1 play fps 58.1 copy 0.0 idle [0.0, 0.0]
gpui-wl-intel-10000-fullcopy zoom p50/p95 17.1/26.0 drag 17.1/32.0 type 35.9/42.8 play fps 20.6 copy 13.5/19.2 idle [0.0, 0.0]
gpui-x11-lvp-10000-fullcopy zoom p50/p95 16.0/16.0 drag 16.0/16.0 type 48.0/64.0 play fps 13.7 copy 20.3/29.5 idle [0.2, 13.6]
