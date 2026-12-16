"""Regenerate the sample project's finishes with Python 3 and NumPy."""
from pathlib import Path
import json
import struct
import zlib
import numpy as np

root = Path(__file__).parent
size = 128
y, x = np.mgrid[:size, :size] * (2*np.pi/size)
rng = np.random.default_rng(71)


def png(name, rgb):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag+data))
    rows = b''.join(b'\0'+row.tobytes() for row in rgb.clip(0, 255).astype('u1'))
    header = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    (root/name).write_bytes(b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR', header)
                            + chunk(b'IDAT', zlib.compress(rows, 9))+chunk(b'IEND', b''))


def finish(name, color, rough, metal=0, pattern=None, relief=0, **lobes):
    doc = dict(shading='Pbr', base_color=[*color[:3], 1], roughness=rough, metallic=metal)
    if len(color) == 4:
        doc.update(base_color=color, alpha='Blend')
    if lobes:
        doc['lobes'] = lobes
    if pattern is not None:
        doc['base_color_texture'] = f'finishes/{name}.png'
        png(name+'.png', np.repeat((201+pattern[..., None]*49), 3, axis=2))
        slope = [(np.roll(pattern, 1, axis)-np.roll(pattern, -1, axis))*relief for axis in (1, 0)]
        normal = np.stack([*slope, np.ones_like(x)], axis=-1)
        doc['normal_texture'] = f'finishes/{name}-n.png'
        png(name+'-n.png', 128+127*normal/np.linalg.norm(normal, axis=-1, keepdims=True))
    (root/f'{name}.material.json').write_text(json.dumps(doc, indent=2)+'\n')


def noise(stretch=1):
    # Integer Fourier frequencies keep the first derivative continuous at the seam.
    return sum(np.sin(x*rng.integers(1, 18)+y*rng.integers(-16, 17)*stretch
                      +rng.uniform(0, 6.28)) for _ in range(32))/9


s = np.sin
grain = rng.normal(size=x.shape)
wood = s(18*y+3*s(x)+s(3*x+y)+.7*noise())*.52+.28*s(47*y+5*s(x))+.18*grain
joint = (np.cos(8*y)>.94) | (np.cos(4*x+np.pi*np.floor(8*y/(2*np.pi)))>.99)
finish('enamel', [.035,.46,.52], .31, .24, clearcoat=.42)
finish('brushed', [.79,.82,.86], .39, 1, .13*grain+.22*s(47*y+.1*s(x)), .057, anisotropy=.94)
finish('chrome', [.84,.87,.9], .075, 1)
finish('gold', [1,.71,.29], .22, 1)
finish('oak', [.75,.39,.17], .79, 0, wood, .39)
finish('walnut', [.45,.16,.058], .24, 0, .64*s(11*y+3*s(x)+noise()*.42)+.16*grain, .065, clearcoat=.55)
finish('stone', [.69,.74,.8], .58, 0, .45*noise()-abs(s(x*3+y+noise()*.6))**18, .16)
finish('concrete', [.51,.48,.43], .85, 0, noise()*.55+grain*.26-(grain<-2)*1.2, .25)
finish('brick', [.71,.18,.085], .84, 0, np.where(joint,-1.6,noise()+grain*.2), .48)
finish('linen', [.045,.32,.67], .88, 0, .5*s(32*x)*s(32*y)+.2*grain, .48)
finish('leather', [.33,.077,.035], .47, 0, abs(noise(2))-.4+grain*.13, .21)
finish('lacquer', [.61,.013,.043], .33, .44, clearcoat=1, coat_roughness=.095)
finish('skin', [.79,.36,.23], .52, 0, grain*.08, .14, scattering=.82, transmittance=.35)
finish('wax', [1,.63,.23], .44, scattering=.9, transmittance=.7, wax_mix=1)
finish('glass', [.32,.82,.95,.28], .085)
finish('water', [.038,.36,.46,.78], .15, .12, .18*noise(2)+.21*s(13*y+2*s(3*x)), .24)
finish('plastic', [1,.43,.023], .34)
finish('rubber', [.032,.038,.054], .84)
finish('ground', [.39,.22,.098], .94, 0, noise()+grain*.44, .36)
finish('grass', [.21,.45,.075], .86, 0, .7*noise()+s(39*x+s(y)*6)*.16+grain*.21, .24)
