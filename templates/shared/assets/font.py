"""uv run --with fonttools python templates/shared/assets/font.py"""
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from pathlib import Path

# Original 5x7 capitals. Each hexadecimal pair is one row, MSB on the left.
rows = """
0e11111f111111 1e11111e11111e 0f10101010100f 1e11111111111e
1f10101e10101f 1f10101e101010 0f10101711110f 1111111f111111
0e04040404040e 0702020202120c 11121418141211 1010101010101f
111b1515111111 11191513111111 0e11111111110e 1e11111e101010
0e11111115120d 1e11111e141211 0f10100e01011e 1f040404040404
1111111111110e 11111111110a04 11111115151b11 11110a040a1111
11110a04040404 1f01020408101f
0e11131519110e 040c040404040e 0e11010204081f 1e01010e01011e 02060a121f0202
1f10101e01011e 0e10101e11110e 1f010204080808 0e11110e11110e 0e11110f01010e
00000000000000 01010204081010 0000001f000000
""".split()
alphabet='ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 /-'
names=['g'+str(i) for i in range(len(rows))]
font=FontBuilder(1000,isTTF=True)
font.setupGlyphOrder(['.notdef']+names)
font.setupCharacterMap({ord(c):n for c,n in zip(alphabet,names,strict=True)})
glyphs={'.notdef':TTGlyphPen(None).glyph()}
for name,bits in zip(names,rows):
    pen=TTGlyphPen(None)
    for row,value in enumerate(bytes.fromhex(bits)):
        y=(6-row)*100
        for col in range(5):
            if value&(16>>col):
                x=col*100
                pen.moveTo((x,y))
                for pt in [(x,y+100),(x+100,y+100),(x+100,y)]:
                    pen.lineTo(pt)
                pen.closePath()
    glyphs[name]=pen.glyph()
font.setupGlyf(glyphs)
font.setupHorizontalMetrics({n:(620,0) for n in glyphs})
font.setupHorizontalHeader(ascent=850,descent=-150)
font.setupNameTable({'familyName':'Station','styleName':'Regular','fullName':'Station Regular','psName':'Station-Regular','uniqueFontIdentifier':'Station Regular 1.0','version':'Version 1.0'})
font.setupOS2(sTypoAscender=850,sTypoDescender=-150,usWinAscent=850,usWinDescent=150)
font.setupPost()
font.font.recalcTimestamp=False
font.font['head'].created=font.font['head'].modified=3800000000
font.save(Path(__file__).with_name('station.ttf'))
