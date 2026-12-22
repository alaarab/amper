"""Rebuild atlas.png with python3 bake.py using Pillow, NumPy and SciPy."""
from pathlib import Path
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
# Within each connected contour, measure the shortest path from the
# centre of either foot. Sixteen directions keep diagonal costs smooth.
from scipy.sparse import coo_matrix
from scipy.sparse.csgraph import dijkstra
from scipy.ndimage import gaussian_filter

gate = inside[:,:512]
ids = np.arange(gate.size).reshape(gate.shape)
edges = []
for dy,dx in [(0,1),(1,0),(1,1),(1,-1),(2,1),(2,-1),(1,2),(1,-2)]:
    a = ids[gate & np.roll(gate,(-dy,-dx),(0,1))]
    edges.append((a,a+dy*512+dx,np.full(a.shape,np.hypot(dx,dy))))
a,b,cost = map(np.concatenate,zip(*edges))
graph = coo_matrix((cost,(a,b)), shape=(gate.size,gate.size)).tocsr()
phase = np.zeros_like(distance)
for feet,lead in [([6,34],0),([16,24],2/60)]:
    seeds = ids[448,16+12*np.array(feet)]
    travel = dijkstra(graph,directed=False,indices=seeds,min_only=True).reshape(gate.shape)
    valid = np.isfinite(travel)
    travel = travel[valid]
    phase[:,:512][valid] = (travel/travel.max()*(.83-.25)-lead)
# Extend arrival time along the contour normals for a soft, rounded spill.
nearest = edt(~gate,return_distances=False,return_indices=True)
phase[:,:512] = gaussian_filter(phase[:,:512][tuple(nearest)],2)
# Wider SDF range around the mark for a ten-pixel bloom at full HD.
distance[:,:512] *= .375
atlas = np.stack((128+distance*8, (phase+.04)*400),axis=-1)
# Rank a periodic blue-noise tile by removing the densest dot, then
# filling the emptiest cell. The red channel here includes the R.
# Only the gate uses green for arrival times, so green is free here.
def blue_noise(n=64):
    y,x = np.indices((n,n))
    r2 = np.minimum(y,n-y)**2 + np.minimum(x,n-x)**2
    kernel = np.exp(-r2/(2*1.5**2))
    dots = np.zeros((n,n),bool)
    dots.flat[np.random.default_rng(51).choice(n*n,n*n//8,replace=False)] = True
    def stamp(i):
        return np.roll(kernel,divmod(int(i),n),(0,1))
    density = sum(stamp(i) for i in np.flatnonzero(dots))
    for _ in range(n*n):
        i = np.where(dots,density,-np.inf).argmax()
        dots.flat[i] = False
        density -= stamp(i)
        j = np.where(dots,np.inf,density).argmin()
        dots.flat[j] = True
        density += stamp(j)
        if i == j:
            break
    ranks = np.empty((n,n),np.int32)
    seed, initial = dots.copy(),density.copy()
    for rank in reversed(range(seed.sum())):
        i = np.where(dots,density,-np.inf).argmax()
        ranks.flat[i] = rank
        dots.flat[i] = False
        density -= stamp(i)
    dots,density = seed,initial
    for rank in range(seed.sum(),n*n):
        i = np.where(dots,np.inf,density).argmin()
        ranks.flat[i] = rank
        dots.flat[i] = True
        density += stamp(i)
    return ranks*255/(n*n-1)

atlas[:64,1440:1504,1] = blue_noise()
Image.fromarray(np.clip(atlas,0,255).round().astype('u1')).save(root/"atlas.png",optimize=True)
