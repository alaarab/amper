# Rebuild with python3 sting.py using NumPy, SciPy and FFmpeg.
"""Render the Amperhall gate from oscillators, filtered noise and synthetic rooms."""
import os
import re
import subprocess
from pathlib import Path

import numpy as np
from scipy import signal
from scipy.io import wavfile

os.chdir(Path(__file__).resolve().parent)
R = 48000
N = 124800
t = np.arange(N) / R
x = t - .850
u = np.maximum(0, x)
rng = np.random.default_rng(3550)
tau = 2*np.pi
root = 51.913
mix = np.zeros((N, 2))


def rise(a, b, clock=t):
    return .5 - .5*np.cos(np.pi*np.clip((clock-a)/(b-a), 0, 1))


def band(data, lo, hi):
    sos = signal.butter(2, [lo, hi], fs=R, btype='bandpass', output='sos')
    return signal.sosfilt(sos, data)


def air(lo, hi):
    z = band(rng.normal(size=N), lo, hi)
    return z/z.std()


def place(sound, pan=0):
    mix[:] += sound[:, None]*np.sqrt([1-pan, 1+pan])


# Furnace pressure and grain. Gradually open the upper band.
heat = rise(.11, .84)*(1-rise(.82, 1.12))
for h, level in [(1,.064), (2,.102), (3,.049), (4,.022)]:
    place(level*heat*np.cos(tau*root*h*x))
for p in [-.82, .82]:
    place(heat*(.030*air(80,410) + .011*heat*air(460,1900)
                + .004*heat**3*air(2200,6300)), p)

# A padded hammer head compresses into the gate. Integrate a brief pitch drop.
contact = rise(-.004, 0, x)
phase = tau*(root*x + 35*.022*(1-np.exp(-np.maximum(x,-.004)/.022)))
place(contact*(.68*np.exp(-u/.145)*np.cos(phase)
               + .31*np.exp(-u/.084)*np.cos(phase*1.98)
               + .15*np.exp(-u/.036)*np.cos(phase*3.11)))
place(contact*np.exp(-u/.013)*(.082*air(350,1900)+.036*air(1900,6500)))

# Paired modes of a cast plate, slightly split for slow beating.
for f, amp, decay in [(207.65,.185,.44),(311.8,.144,.48),(417,.09,.32),
                      (623.3,.119,.54),(844,.055,.23),(1247,.077,.42),
                      (1586,.036,.15),(2111,.045,.28),(2756,.032,.19),
                      (3761,.025,.25),(4989,.018,.16),(6642,.013,.11)]:
    for side in [-1,1]:
        freq = f + side*(.32+f*.00063)
        place(.5*amp*contact*np.exp(-u/decay)*np.cos(tau*freq*x), side*.66)

# Sympathetic strings, with the lowest octave kept in the center.
for h, amp in [(2,.20),(3,.164),(4,.109),(6,.070),(8,.044),(12,.028)]:
    for p in [-.88,0,.88]:
        f = h*root*(1+p*.0021)
        env = rise(0,.104+.009*h,u)*np.exp(-u/(.79-.019*h))
        place(amp*env*np.sin(tau*f*x+rng.uniform(-2,2))*.58, p if h>2 else 0)
for p in [-.91,.91]:
    for h in [24,36,48,60,72,96,120]:
        env = rise(.015,.19,u)*np.exp(-u/.49)
        place(.006*env*np.sin(tau*(h*root+rng.normal()*6)*x+rng.random()*tau),p)

# Diffuse early reflections and a darker, longer return.
dry = mix.mean(axis=1)
for channel in range(2):
    for lo,hi,life,gain in [(145,1850,.275,.32),(1850,9800,.18,.23)]:
        ir = rng.normal(size=N)*rise(.013,.048)*np.exp(-t/life)
        ir /= np.linalg.norm(ir)
        mix[:,channel] += gain*signal.fftconvolve(band(dry,lo,hi),ir)[:N]

mix = signal.sosfiltfilt(signal.butter(2,22,'highpass',fs=R,output='sos'),mix,axis=0)
mix = np.tanh(mix*1.18)*(1+.24*np.exp(-(x[:,None]/.0035)**2))
window = rise(.08,.11)*(1-rise(2.18,2.595))
mix *= window[:,None]
mix -= window[:,None]*mix.sum(axis=0)/window.sum()


def ff(*args):
    return subprocess.run(['ffmpeg','-nostdin','-hide_banner','-y','-i','sting.wav',
                           *args],check=True,stderr=subprocess.PIPE,text=True,timeout=20).stderr


def master(gain):
    pcm = np.rint(mix*gain*32768)
    assert abs(pcm).max()<32768
    wavfile.write('sting.wav', R, pcm.astype('<i2'))
    report = ff('-af','ebur128=peak=true','-f','null','-').split('Summary:')[-1]
    print(report)
    return [float(re.search(key+r'\s+([-\d.]+)',report)[1]) for key in ('I:', 'Peak:')]


gain = .80/abs(mix).max()
lufs, peak = master(gain)
lufs, peak = master(gain*10**(min(-16-lufs,-1.2-peak)/20))
rate, data = wavfile.read('sting.wav')
samples = data.astype(float)/32768
hit = np.argmax(abs(samples))//2
dc = samples.mean(axis=0)
print(hit, hit/R, dc, np.max(abs(np.diff(samples,axis=0))))
assert rate == R and data.shape == (N,2) and data.dtype == np.int16
assert abs(hit/R-.850) <= .005 and peak <= -1 and abs(lufs+16)<.5
assert not data[:240].any() and not data[-240:].any()
assert abs(dc).max() < 1e-6
# The engine ships this copy. sting.wav stays as the master.
ff('-map_metadata','-1','-fflags','+bitexact','-flags:a','+bitexact',
   '-c:a','libvorbis','-q:a','10','sting.ogg')
