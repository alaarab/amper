"""Rebuild the R8 atlas and provisional audition sound with Pillow, NumPy and SciPy."""
from pathlib import Path
import sys
import wave
import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy.ndimage import distance_transform_edt as edt

root = Path(__file__).parent
mask = Image.new("L", (1536, 512))
pen = ImageDraw.Draw(mask)
for contour in [
    [(2,36),(2,15),(20,3),(38,15),(38,36),(30,36),(30,20),(20,12),(10,20),(10,36)],
    [(14,36),(14,22),(20,17),(26,22),(26,36),(22,36),(22,27),(18,27),(18,36)],
]:
    pen.polygon([(16+x*12,16+y*12) for x,y in contour], 255)
font = ImageFont.truetype(str(root/"Alegreya-Bold.ttf"), 196)
for i, letter in enumerate("AMPERHALL"):
    x = 512 + i%5*192 + 96
    y = i//5*224 + 174
    pen.text((x,y), letter, 255, font=font, anchor="ms")
    print(letter, font.getlength(letter))
# Separate outer and inner diamonds. The shader strokes the outer zero contour.
for x,r in [(1344,56),(1472,24)]:
    pen.polygon([(x-r,352),(x,352-r),(x+r,352),(x,352+r)],255)
inside = np.asarray(mask)>127
distance = edt(inside)-edt(~inside)
distance -= np.sign(distance)*.5
np.clip(128+distance*8,0,255).round().astype('u1').tofile(root/"atlas.r8")

def placeholder():
    rate = 24000
    t = np.arange(int(2.6*rate))/rate
    s = np.maximum(t-.85,0)
    tone = .09*np.sin(2*np.pi*(68*t+12*t*t))*np.sin(np.pi*np.minimum(t/.85,1))**2
    for hz, gain, decay in [(82,.46,3),(164,.19,4),(329,.12,2),(493,.1,2),(988,.06,4),(2431,.05,9)]:
        tone += gain*np.sin(2*np.pi*hz*s)*np.exp(-decay*s)*(1-np.exp(-500*s))
    with wave.open(str(root/"sting.wav"),"wb") as f:
        f.setparams((1,2,rate,0,"NONE",""))
        f.writeframes((tone*np.clip((2.6-t)*3,0,1)*32000).astype("<i2").tobytes())

if __name__ == "__main__" and "--placeholder" in sys.argv:
    placeholder()
