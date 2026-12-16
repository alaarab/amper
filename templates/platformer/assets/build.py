"""uv run --with pillow python templates/platformer/assets/build.py"""
from pathlib import Path
from PIL import Image, ImageDraw
import random
import json

out = Path(__file__).parent
rng = random.Random(2)
ink, rock, moss, mint, ice, gold, orange, red = [
    '#'+x for x in '12203e 243c60 087e88 42d6ac fff3ce ffd052 f88223 ef3d59'.split()]
def canvas(w,h):
    global im, d
    im=Image.new('RGBA',(w,h))
    d=ImageDraw.Draw(im)

sheet=Image.new('RGBA',(112,16))
for i in range(7):
    canvas(16,16)
    if i<5:
        for x in range(16):
            y=15-x if i==1 else 0
            if i==2:
                d.line((x,0,x,3), ink)
                d.line((x,0,x,1), gold if x%6 else orange)
                continue
            d.line((x,y,x,15),ink)
            if i!=3:
                for j,c in enumerate([ice,gold if i==4 else mint,orange if i==4 else moss,moss]):
                    d.point((x,y+j),c)
                if x%7<3:
                    d.line((x,y+3,x,y+5),moss)
        for _ in range(5):
            x,y=rng.randrange(14),rng.randrange(7,15)
            if im.getpixel((x,y))[:3]==(18,32,62) and i!=2:
                d.line((x,y,x+1,y),rock)
    elif i==5:
        for r,c in [(7,ink),(6,orange),(5,gold),(2,ice)]:
            d.polygon([(8,8-r),(8+r-1,8),(8,8+r),(9-r,8)],c)
    else:
        for x in (0,8):
            d.polygon([(x,15),(x+4,3),(x+7,15)],red,ink)
            d.line((x+3,9,x+4,6),ice)
    sheet.paste(im,(16*i,0))
sheet.save(out/'tiles.png')

sheet=Image.new('RGBA',(24*6,24))
for i in range(6):
    canvas(24,24)
    y=[1,0,1,1,0,1][i]
    def oval(x,a,w,h,c):
        d.ellipse((x,a+y,x+w,a+y+h),c,ink)
    d.polygon([(8,12),(1,8+y),(3,12),(0,14),(8,15)],orange,ink)
    for side,x in enumerate((6,12)):
        shift=[0,0,2,-2,2,-1][i]*(1 if side else -1)
        oval(x+shift,18-(2 if i==4 else 0),6,3,orange)
    oval(5,9,13,11,ink)
    oval(10,12,7,7,ice)
    oval(4,2,15,11,moss)
    d.rectangle((9,y,12,2+y),moss)
    d.line((5,7+y,17,7+y),ink,2)
    oval(10,3,10,10,gold)
    oval(11,4,8,8,ice)
    oval(14,6,4,4,ink)
    if i==1: d.line((13,8,18,8),ice,2)
    else: d.point((15,7+y),ice)
    oval(17,10,5,2,orange)
    d.rectangle((5,13+y,17,14+y),gold)
    oval(4,8 if i==4 else 12 if i==5 else 14,5,5,mint)
    sheet.paste(im,(24*i,0))
sheet.save(out/'pip.png')

canvas(384,176)
for y in range(176):
    d.line((0,y,383,y),(51+min(190,y*2),149+min(76,y),202+min(35,y//2)))
d.ellipse((245,19,286,60),ice)
for _ in range(22):
    x,y=rng.randrange(384),rng.randrange(80)
    for k in range(4):
        h=rng.randrange(2,10)
        d.rounded_rectangle((x+k*7,y-h,x+k*7+17,y+2),3,'#e0f4ef')
for x in range(-10,420,37):
    y=rng.randrange(50,103)
    d.polygon([(x-60,150),(x,y),(x+60,150)],'#79baca')
    d.polygon([(x,y),(x+60,150),(x+6,150)],'#549db6')
    d.polygon([(x-15,y+25),(x,y),(x+15,y+25),(x+4,y+19),(x,y+26),(x-6,y+18)],'#d6f4ee')
im.save(out/'sky.png')
canvas(384,176)
for n,c in enumerate(['#367d94','#22546e','#1c3957']):
    for x in range(0,399,10):
        y=rng.randrange(82,122)+n*14
        d.rectangle((x-1,y,x+1,176),c)
        for h in [0,8,16]:
            r=6+h//3
            d.polygon([(x-r,y+h+15),(x,y+h),(x+r,y+h+15)],c)
im.save(out/'forest.png')

level=json.loads((out.parent/'tilemap.json').read_text())
tiles=level['set']['tiles']
square=[[-8,-8],[8,-8],[8,8],[-8,8]]
for i in range(5):
    polygon={1:[[8,-8],[8,8],[-8,8]],2:[[-8,-8],[8,-8],[8,-4],[-8,-4]]}.get(i,square)
    tiles[str(i)]=dict(atlas=0,region=[16*i,0,16,16],collision=[polygon],one_way=i==2)
level['set']['atlases']['0']='assets/tiles.png'
cells=[]
for x in range(18):
    y=9 if x<5 else 8 if x<10 else 7 if x<14 else 6
    cells.append([x,y,1 if x==5 else 2 if 10<=x<14 else 4 if x>=14 else 0])
    if x<10 or x>=14:
        cells.extend([x,j,3] for j in range(y+1,11))
level['layers'][0]['chunks']=cells
(out.parent/'tilemap.json').write_text(json.dumps(level,indent=2)+'\n')
