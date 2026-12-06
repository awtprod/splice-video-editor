"""Records the reference's grade tables (color_grade.py) for splice-engine's colour tests.

Run from the repository root: python3 native/conformance/tools/colour-tables.py
Writes native/conformance/traces/colour-tables.json.gz: per case, the clip colour, and samples
of each table the reference builds (every 37th entry of the 1D tables, every 89th of the
hue-vs-saturation lattice), plus the colour the reference evaluates at keyframe times.
Test-only; changes no application file.
"""
import gzip
import json
import random
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
import color_grade  # noqa: E402

rng = random.Random(20261206)


def wheel(low, high, default, chance=.6):
    if rng.random() > chance:
        return None
    return [round(rng.uniform(low, high), 4) if rng.random() < .7 else default for _ in range(4)]


def curve():
    n = rng.randint(2, 6)
    xs = sorted(rng.sample(range(1, 99), n - 2))
    pts = [[0, round(rng.uniform(0, .2), 4)]] + [[x/100, round(rng.uniform(0, 1), 4)] for x in xs] + [[1, round(rng.uniform(.8, 1), 4)]]
    return pts


def grade():
    g = {}
    for name, (low, high, default) in color_grade.WHEELS.items():
        w = wheel(max(low, -.5), min(high, 2.5), default)
        if w:
            g[name] = w
    if rng.random() < .4:
        g['pivot'] = round(rng.uniform(.1, .9), 3)
    if rng.random() < .5:
        g['curves'] = {k: curve() for k in color_grade.CURVES if rng.random() < .5}
    if rng.random() < .4:
        hs = sorted(rng.sample(range(0, 99), rng.randint(1, 5)))
        g['hueSat'] = [[h/100, round(rng.uniform(0, 2), 3)] for h in hs]
    return g


def colour():
    c = {}
    for key, (low, high, base) in color_grade.ANIMATED.items():
        if rng.random() < .35:
            c[key] = round(rng.uniform(low, high), 2)
    if rng.random() < .8:
        c['grade'] = grade()
    return c


def sample(values, step):
    return [[i, float(values[i])] for i in range(0, len(values), step)] + [[len(values)-1, float(values[-1])]]


cases = []
fixed = [{}, {'brightness': 140}, {'contrast': 160, 'grade': {'pivot': .3}}, {'saturation': 0},
         {'saturation': 250}, {'exposure': 1.5, 'temperature': 40, 'tint': -30},
         {'grade': {'lift': [.1, 0, -.1, .05], 'gamma': [.2, 0, 0, -.1], 'gain': [1.2, 1, .8, 1.1], 'offset': [0, .02, 0, 0]}},
         {'grade': {'curves': {'master': [[0, 0], [.5, .6], [1, 1]], 'red': [[0, .1], [1, .9]]}}},
         {'grade': {'hueSat': [[0, 2], [.33, 0], [.66, 1]]}}, {'grade': {'hueSat': [[.5, .25]]}},
         {'grade': {'bypass': True, 'gain': [2, 2, 2, 2]}, 'exposure': 1}]
for c in fixed + [colour() for _ in range(30)]:
    t = color_grade.tables(c)
    cases.append({
        'color': c,
        'pre': sample(t['pre'], 37) if t['pre'] else None,
        'matrix': t['matrix'],
        'post': [sample(p, 37) for p in t['post']] if t['post'] else None,
        'hueSat': sample(t['hueSat'], 89) if t['hueSat'] else None,
    })

# Grade keyframes: the colour at each key time (linear between other properties' keys).
keyed = []
for _ in range(12):
    clip = {'color': {'exposure': .5, 'saturation': 120}, 'keyframes': {}}
    for key, (low, high, base) in color_grade.ANIMATED.items():
        if rng.random() < .5:
            times = sorted(rng.sample(range(0, 80), rng.randint(1, 3)))
            clip['keyframes'][key] = [{'time': t/20, 'value': round(rng.uniform(low, high), 2)} for t in times]
    times = color_grade.key_times(clip)
    keyed.append({'clip': clip, 'times': times,
                  'colors': [{k: v for k, v in color_grade.color_at(clip, t).items() if k in color_grade.ANIMATED} for t in times]})

out = ROOT/'native/conformance/traces/colour-tables.json.gz'
with gzip.open(out, 'wt') as f:
    json.dump({'tables': cases, 'keyframes': keyed}, f)
print(out, len(cases), len(keyed))
