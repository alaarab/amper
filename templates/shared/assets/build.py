"""Rebuild station audio and the two island scenes with Python 3."""
import json
import math
import random
import struct
import wave
from pathlib import Path

here = Path(__file__).parent
rng = random.Random(7)
sounds = {}
for cue, duration, start, end in [('jump',.21,330,945),('pickup',.32,784,1175),
                                   ('footstep',.095,145,45),('click',.065,980,540)]:
    phase = 0
    frames = bytearray()
    for i in range(int(duration*22050)):
        t = i/(duration*22050)
        f = start+(end-start)*(int(t>.34) if cue=='pickup' else t)
        phase += math.tau*f/22050
        sample = math.sin(phase)+.2*math.sin(2*phase)
        if cue=='footstep':
            sample += .55*rng.uniform(-1,1)
        frames.extend(struct.pack('<h',int(9000*sample*min(1,t*40)*(1-t)**2)))
    with wave.open(str(here/(cue+'.wav')),'wb') as out:
        out.setparams((1,2,22050,0,'NONE',''))
        out.writeframes(frames)
    sounds[cue] = dict(files=[cue+'.wav'], bus='ui' if cue=='click' else 'sfx')
(here/'bank.json').write_text(json.dumps(dict(sounds=sounds),indent=2)+'\n')

def node(name,x,y,z,w=1,h=1,d=1):
    scene[name] = dict(components=dict(Mesh={}),transform=dict(translation=[x,y,z],
                       scale=[w,h,d],rotation=[0,0,0,1]))

for template in ('top-down','third-person'):
    scene = {}
    node('floor',0,-.2,0,12,.35,12)
    node('player',0,.5,1,.8,1,.8)
    node('beacon',3,.58,-3,.72,.72,.72)
    for i in range(6):
        for j in range(6):
            node(f'tile{(i+j)%2}_{i}{j}',2*i-5,-.05,2*j-5,1.985,.1,1.985)
        for s in (-1,1):
            node(f'wall_{i}_{s}',s*6.16,.16,2*i-5,.32,.48,1.95)
            node(f'rail_{i}_{s}',2*i-5,.16,s*6.16,1.95,.48,.32)
    for i,(x,z) in enumerate([(-5,-5),(5,-5),(5,5),(-5,5),(-5,0),(5,0)]):
        node(f'pine_{i}',x,0,z)
    if template=='third-person':
        for i in range(15):
            node(f'isle_{i}',i*3-21,-6,-13-i%3,5,5.5+(i*7%5)*.48,5)
        for i in range(7):
            node(f'cloud_{i}',i*6-18,0.7+i%3,-22,6,1,3)
    path = here.parents[1]/template/'main.json'
    path.write_text('{\n'+',\n'.join(f'  "{k}": '+json.dumps(v) for k,v in scene.items())+'\n}\n')
