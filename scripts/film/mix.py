"""Music, keys, printer and hits in one file, placed by the plan of the film."""
import json, random, subprocess
import numpy as np, pyloudnorm as pl, soundfile as sf
from scipy.ndimage import minimum_filter1d, uniform_filter1d
from scipy.signal import resample_poly
SR = 48000; N = 104 * SR; random.seed(4)
S = json.loads(subprocess.check_output(["node","-e","""globalThis.window=globalThis;require('./assets/film.js');
const fs=require('fs');const out=[];for(const s of SCENES){if(s.rec==='race'){out.push({rec:s.rec,start:s.start,end:s.end,keys:[],typed:[]});continue}eval(fs.readFileSync('assets/rec/'+s.rec+'.js','utf8'));const r=FILM[s.rec];
let prev=null,typed=[];for(const f of r.frames){const c=f.cur&&f.cur.join();if(c&&c!==prev&&prev)typed.push(f.t);prev=c}
out.push({rec:s.rec,start:s.start,end:s.end,keys:r.keys.map(k=>s.start+filmTime(s,k[0])),typed:s.rec!=='result'&&s.rec!=='chart'&&s.rec!=='board'?typed.map(t=>s.start+filmTime(s,t)):[]})}console.log(JSON.stringify(out))"""]))
fx = np.zeros((N, 2)); lib = {}
def load(n):
    if n not in lib: x, sr = sf.read(f"sfx/{n}.wav", always_2d=True); lib[n] = np.repeat(x, 2, 1) if x.shape[1] == 1 else x
    return lib[n]
def put(n, t, db, cut=None):
    x = load(n) * 10 ** (db / 20); i = int(t * SR)
    if i < 0: x, i = x[-i:], 0
    if cut: x = x[: int(cut * SR)]
    x = x[: N - i]; fx[i : i + len(x)] += x
exec(compile(open('hits.py').read(), 'hits.py', 'exec'))
music, sr = sf.read("music.wav", always_2d=True); assert sr == SR
mix = music[:N] + fx * 0.8
lufs = pl.Meter(SR).integrated_loudness(mix); mix *= 10 ** ((-15.0 - lufs) / 20)
# A limiter that looks ahead 5 ms and lets go in 80 ms.
over = np.max(np.abs(resample_poly(mix, 4, 1)).reshape(N, 4, 2), axis=(1, 2)); need = np.minimum(1, 0.76 / np.maximum(over, 1e-9))
g = uniform_filter1d(minimum_filter1d(need, 960), 480); mix *= g[:, None]
sf.write("assets/mix.wav", mix, SR, subtype="PCM_16")
print("before", round(lufs, 1), "after", round(pl.Meter(SR).integrated_loudness(mix), 1), "peak dBTP", round(20 * np.log10(np.abs(resample_poly(mix, 4, 1)).max()), 2), "limited", round(float((g < 0.99).mean()), 3), "least", round(float(g.min()), 2))
