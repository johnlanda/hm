# Draws the launch screen's frames: Ascent.txt and Catch.txt beside this file.
# Run it with Pillow installed. It is the Belay title study's generator, with
# the canvas made larger than the picture; walk, camp and eight are kept as
# they were and are not written out.
from PIL import Image,ImageDraw,ImageFont
from pathlib import Path
colors='20211f 353632 50514a 989a91 bfc4c3 e0dfd6 f7f6eb ff5b13 ff9b55'.split()
rgb=[tuple(bytes.fromhex(c)) for c in colors]
# The picture a terminal shows is the 96 by 48 middle of a larger canvas, so
# that a window of another shape shows more of the scene and nothing has to
# be made up at its edges. Coordinates are those of the middle: x from LEFT
# to RIGHT and y from TOP to BOT, with 0,0 the middle's top left corner.
CW,CH,OX,OY=192,144,48,48
LEFT,RIGHT,TOP,BOT=-OX,CW-OX,-OY,CH-OY
def at(p):return [v+(OY if i%2 else OX) for i,v in enumerate(p)]
def line(c,*p,w=1):d.line(at(p),c,width=w,joint='curve')
def shape(c,*p):d.polygon(at(p),c)
def box(c,*p):d.rectangle(at(p),c)
def dot(c,x,y):d.point((x+OX,y+OY),c)
def ascent(t):
 # holds repeat at 12px. Half a pitch per arm movement.
 h=t//2
 # Top rope with a shallow curve to harness
 line(7,25,0,24,7,23,13,26,18)
 a=t%12
 x=[0,0,0,0,0,0,0,0,0,0,0,0][a]
 y=[0,0,1,1,1,1,1,0,0,0,0,0][a]
 # Reaching limb, then fixed as the body comes up
 arm=[(36,9),(35,9),(34,8),(34,7),(35,6),(36,6),(37,6),(39,6),(39,7),(39,7),(39,8),(39,8)][a]
 foot=[(39,27),(38,27),(36,26),(35,25),(34,24),(34,23),(35,23),(36,24),(36,25),(36,25),(36,26),(36,26)][a]
 if t>=12:
  arm=[(39,9),(38,9),(36,8),(35,7),(35,6),(35,5),(36,5),(36,6),(36,7),(36,7),(36,8),(36,8)][a]
  foot=[(36,27),(35,27),(34,26),(33,25),(34,24),(35,23),(37,23),(39,24),(39,25),(39,25),(39,26),(39,26)][a]
 planted=(39 if t<12 else 36,9+a//2)
 shoe=(36 if t<12 else 39,21+a//2)
 for c,(u,v) in [(3,shoe),(5,foot)]:
  line(c,29,18+y,34,v-5,u-1,v,w=2);line(6,u-2,v-1,u,v-1)
 for c,(u,v) in [(3,planted),(5,arm)]:
  line(c,30,13+y,34,v+4,u,v,w=2);dot(6,u,v)
 shape(5,29,11+y,32,13+y,30,18+y,26,18+y,27,14+y)
 box(2,25,12+y,27,16+y);line(4,25,12+y,26,12+y)
 box(7,26,17+y,31,18+y);dot(6,31,17+y)
 box(4,29,9+y,32,11+y);dot(0,32,10+y)
 box(7,28,8+y,32,9+y);line(7,29,7+y,31,7+y);line(8,29,8+y,30,8+y);dot(7,33,9+y)
 line(7,26,18+y,24,22+y,23,27,23+(t//6%2),31)
import math,random
W,H=96,48
def new():
 global im,d
 im=Image.new('L',(CW,CH));d=ImageDraw.Draw(im)
def clamp(n):return min(1,max(0,n))
def smooth(n):
 a=clamp(n);return a*a*(3-2*a)
def fade(c,n):
 if n>=1:return c
 return round(min(c,5)*clamp(n))
glyphs=[
[126,127,99,99,126,99,99,127,126],
[127,127,96,96,126,96,96,127,127],
[96,96,96,96,96,96,96,127,127],
[62,127,99,99,127,127,99,99,99],
[99,99,99,54,62,28,28,28,28]]
def title(y=18,b=1,cut=96,light=-10):
 for j,g in enumerate(glyphs):
  for v,row in enumerate(g):
   for u in range(7):
    x=26+9*j+u
    if row & (64>>u) and x<cut:
     dot(7 if 0<=light-x+v//2<=2 else fade(6,b),x,y+v)
# planar path in rope order. An entry tagged + is a bridge, - is a tunnel.
nodes=[(-42,0),(-22,0,'+A'),(-11,0),(-7,-1),(-2,-5,'-B'),(4,-9),(9,-11),(14,-11),(18,-9),(21,-5),(22,0,'+C'),(21,5),(18,9),(14,11),(9,11),(5,9),(2,5,'-D'),(-2,-5,'+B'),(-5,-9),(-9,-11),(-14,-11),(-18,-9),(-21,-5),(-22,0,'-A'),(-21,5),(-18,9),(-14,11),(-9,11),(-4,9),(2,5,'+D'),(7,1),(11,0),(22,0,'-C'),(42,0)]
def knot(frac,cy,mini=False):
 if frac<=0:return
 scale=.38 if mini else .80
 route=[];cross={}
 for a,b in zip(nodes,nodes[1:]):
  if len(a)==3:cross[a[2]]=len(route)
  n=max(abs(a[0]-b[0]),abs(a[1]-b[1]))
  for z in range(n):
   p=(48+round(scale*(a[0]+(b[0]-a[0])*z/n)),cy+round(scale*(a[1]+(b[1]-a[1])*z/n)))
   route.append(p)
 route.append((48+round(scale*42),cy))
 k=round(clamp(frac)*len(route))
 if k<2:return
 def stroke(seq,c,r):
  for x,y in seq:
   if not r:dot(c,x,y)
   else:d.ellipse((x-r+OX,y-r+OY,x+r+OX,y+r+OY),c)
 w=0 if mini else 1
 stroke(route[:k],0,w+1)
 stroke(route[:k],7,w)
 for a in 'ABCD':
  i=cross['+'+a];j=cross['-'+a]
  if k>max(i,j)-4:
   stroke(route[i-2:min(i+3,k)],0,1 if mini else 2)
   stroke(route[i-5:min(i+6,k)],7,w)
   if not mini:stroke(route[i-2:min(i+3,k)],8,0)
 if k<len(route) and all(abs(k-cross['-'+a])>2 for a in 'ABCD'):dot(6,*route[k-1])
def mark(t,y=30):
 knot(t/14,y+4,True)
def eight(t):
 knot(smooth(t/55),31)
 title(7,b=smooth((t-26)/18),light=(t-32)*3)
# Stars beyond the middle: the same density, placed once.
far=random.Random(8)
beyond=[(x,y) for x,y in ((far.randrange(LEFT,RIGHT),far.randrange(TOP-16,24)) for _ in range(150)) if not(-3<x<99 and -3<y<25)]
def stars(t,dy=0):
 for i,(x,y) in enumerate([(2,20),(7,6),(16,14),(23,3),(29,9),(43,4),(51,11),(67,6),(75,16),(79,2),(86,10),(93,20),(57,1),(34,13)]+beyond):
  a=(t+i*7)%41;dot(5 if a<4 else 3 if a<10 else 2,x,y+dy)
  if a==2:line(3,x-1,y+dy,x+1,y+dy);line(3,x,y+dy-1,x,y+dy+1)
def peak(x,y,h,c=2):
 shape(c,x-h-4,y+h,x-4,y+5,x,y,x+6,y+7,x+8,y+8,x+h+5,y+h)
 shape(c+1,x-h-4,y+h,x-4,y+5,x,y,x-2,y+6,x-4,y+7,x-7,y+12)
 shape(c+1,x,y,x+6,y+7,x+2,y+4,x+2,y+6,x-1,y+2)
 line(c+1,x+5,y+8,x+10,y+13)
def pine(x,y,h,c=1):
 for j in range(h):
  a=round(j*.23)
  if j%4==0:a=max(0,a-1)
  line(c,x-a,y-h+j,x+a,y-h+j)
 line(c,x,y-1,x,y+1)
def wall(t,cam):
 stars(t,cam//6-5)
 # Extend the ridge silhouettes below the viewport, including during rebound.
 # The ridge goes on to the left of the middle; those peaks are drawn first.
 for x,h in [(-66,27),(-49,19),(-31,30),(-14,24),(4,12),(21,25),(39,34),(56,28),(78,21)]:
  peak(x,h+cam//3,72,1)
 # Near forest scrolls faster than the distant peaks.
 for i,h in enumerate([10,7,11,8,12,9,13,11]):pine(-6-i*6,49,h+cam//8)
 for i in range(6):pine(i*6,49,15-i*2+cam//8)
 near=61+cam//2
 # The ground goes on to the left of the middle and below it.
 shape(1,LEFT,near-1,-30,near-7,-12,near-2,0,near-5,0,BOT+60,LEFT,BOT+60)
 box(1,0,80,95,BOT+60)
 shape(1,0,near-5,36,near+1,54,near-4,78,near+1,95,near-6,95,80,0,80)
 for x,h in [(-46,9),(-40,6),(-33,10),(-25,8),(-19,11),(-12,6),(-6,9),(0,10),(5,7),(10,12),(16,9),(20,6),(25,8),(31,5)]:pine(x,near+12,h,0)
 # Repeat the cliff in world space; draw every tile touching the screen.
 start=13+cam
 for k in range((TOP-start)//12-1,(BOT-start)//12+2):
  y=start+k*12
  # The rock goes on to the right of the middle, with the same marks.
  box(1,99,y,RIGHT,y+12)
  for o in range(13,RIGHT-86,13):
   line(2,89+o,y+4,93+o,y+2,94+o,y)
   line(2,86+o,y+7,89+o,y+8,90+o,y+11)
   line(2,92+o,y+6,95+o,y+9,99+o,y+8)
   for x,a in [(91,4),(94,11),(87,10),(97,3),(98,8)]:dot(2,x+o,y+a)
  shape(1,86,y,99,y,99,y+12,86,y+12,84,y+9,86,y+6,89,y+4)
  line(0,85,y,88,y+4,85,y+6,83,y+9,85,y+12)
  line(2,89,y+4,93,y+2,94,y)
  line(2,86,y+7,89,y+8,90,y+11)
  line(2,92,y+6,95,y+9,99,y+8)
  line(3,86,y,89,y+4,86,y+6,84,y+9,86,y+12)
  line(4,83,y+9,86,y+9);line(4,86,y+3,88,y+3)
  for x,a in [(91,4),(94,11),(87,10),(97,3),(98,8)]:dot(2,x,y+a)
  if k%3==0:line(3,99,y-2,96,y+3,97,y+6)

def climb(t):
 global im,d
 cam=round(39*(1-(1-min(1,t/50))**1.22))
 # 24 frames / 12 vertical pixels
 step=round(2*(39*(1-(1-min(1,t/50))**1.22)+max(0,t-40)*.45))
 b=13+cam-step//2
 wall(t,cam)
 saved=im
 new();ascent(step%24)
 sprite=im.crop((22+OX,OY,41+OX,32+OY))
 # isolate only the moving sprite
 new();line(7,68,TOP,68,b);line(7,66,b+31,65,47,65,BOT)
 im.paste(sprite,(65+OX,b+OY),sprite.point(lambda p:255 if p else 0))
 alpha=1-smooth((t-43)/13)
 for y in range(TOP,BOT):
  for x in range(64,84):
   v=im.getpixel((x+OX,y+OY))
   if v and (x<79 or v>=5):
    q=fade(v,alpha)
    if q:saved.putpixel((x+4+OX,y+OY),q)
 im=saved;d=ImageDraw.Draw(im)
 title(cam-21);mark(t-48,cam-9)
def walk(t):
 stars(t)
 cam=round(49*smooth(t/53))
 for x,y in [(4,23),(32,29),(66,25),(89,19),(125,26)]:peak(x-cam//2,y+5,32,1)
 for x in [2,11,21,48,56,76,78,111,128,131,140]:pine(x-cam,44,7+x%9,2)
 # foreground ridge and snow cornice
 for x in range(96):
  y=42+round(math.sin((x+cam)*.15))
  line(1,x,y,x,47);dot(4,x,y)
  if (x+cam)%7<3:dot(2,x,y+2)
 x=round(8+84*clamp(t/61))-cam//5
 y=41+round(math.sin((x+cam)*.15))
 a=t%8
 if t>=60:a=2
 h=y-8-(a%4==2)
 for c,z in [(3,1),(5,-1)]:
  u=[-3,-2,0,2,3,2,0,-2][a]*z
  line(c,x,h+4,x+u//2+1,h+6,x+u,y)
  dot(c,x+u+1,y)
 box(5,x-1,h,x+1,h+4);box(3,x-3,h,x-2,h+3)
 box(4,x,h-2,x+2,h-1);dot(0,x+2,h-2);line(7,x-1,h-3,x+2,h-3);line(7,x,h-4,x+1,h-4)
 line(4,x+1,h+1,x+3,h+3,x+4,h+2);line(3,x+4,h+1,x+5,y)
 # tracked letters come into view as the walker passes below
 title(11,cut=x+2)
 if 25<x<68:line(7,x+2,11,x+2,19)
 mark(t-45,24)
def camp(t):
 stars(t)
 peak(8,17,37,1);peak(29,26,26,1);peak(85,15,40,1);peak(63,28,25,1)
 for x in [0,3,9,14,19,25,31,73,80,84,90,95]:pine(x,43,9+x%11)
 shape(1,0,39,16,40,34,43,58,41,74,42,95,37,95,47,0,47)
 # tent and guy lines
 line(3,29,44,44,29,64,44);shape(7,33,43,44,29,53,31,62,43)
 shape(8,33,43,44,29,54,43);shape(1,38,43,44,32,49,43)
 line(5,33,43,44,29,54,43);line(2,33,44,63,44)
 if t>7:
  shape(7,40,42,44,35,47,42)
  box(8,43,39,45,42);dot(6,44,41)
  for j in range(3):line(2,42-j*2,44+j,46+j*2,44+j)
 for i in range(38):
  x=(i*41+t//3)%96;y=(i*17+t//2+i*i)%48
  if not(23<x<71 and 6<y<23):dot(3 if i%4 else 5,x,y)
 # shooting star and trail
 x=(t-9)*3
 if 0<x<111:
  line(3,x-13,12,x,8);line(7,x-6,10,x,8);dot(6,x,8)
 title(4,b=smooth((t-14)/22),light=x-4)
 mark(t-38,16)
def catch(t):
 if t<13:return climb(t)
 if t<20:
  climb(12)
  if t>15:
   line(7,74,13,74,15);dot(7,74,17)
  return
 # Track the climber in world coordinates; the camera follows with a delay.
 n=t-20
 drop=[0,0,1,2,4,7,11,16,22,29,37,46,55,62,66,68,68,66,63,60,58,57,57,58,59,60,61,61,61,60,60]
 fall=drop[min(n,len(drop)-1)]
 camera=[0,0,0,1,2,4,7,11,16,22,29,37,46,54,60,64,66,66,65,63,61,59,58,57,57,58,59,60]
 cam=12-camera[min(n,len(camera)-1)]
 wall(t,cam)
 # A narrow shadow follows the lettering without slicing the ridgeline.
 ty=66+cam
 if ty<BOT:
  for j,g in enumerate(glyphs):
   for v,row in enumerate(g):
    for u in range(7):
     if row & (64>>u):
      x=26+9*j+u
      box(0,x-1,ty+v-1,x+1,ty+v+1)
  title(ty)
 mark(t-42,ty+12)
 # release, swing away, elastic return and a sheepish wave
 x=74-round(3*smooth(n/13)) if n<14 else round(78-7*math.exp(-(n-14)/10)*math.cos((n-14)*.29))
 y=31+fall+cam-12
 if n<8:
  for i in range(3):dot(4,84-i*2,25+n*n//3+i*3)
 if 0<=n<=3:
  line(7,74,14,74,17);dot(7,74,19)
  line(5,70,16,71,17);line(5,78,16,77,17)
 # rope straightens as the harness loads
 slack=max(0,5-n//2)
 top=78 if n>8 else 72+round(n*0.75)
 line(7,top,TOP,top,0,x+2-slack,y//2,x,y)
 tail=x-4+round(math.sin(n*.35))
 line(7,x,y,x-3,y+4,x-4,y+9,tail,47,tail,BOT)
 reach=round(4*smooth(n/5))
 lean=round(4*smooth(n/12))
 if n>=14:lean=2+round(1.4*math.cos((n-14)*.45)*math.exp(-(n-14)/12))
 hx=x+1-lean
 kick=round(3*math.sin(n*.5)*min(1,n/5)*math.exp(-max(0,n-13)/10))
 # boots and knees
 for c,a,b in [(3,6,6+kick),(5,3,9-kick)]:
  line(c,x,y,x+a,y+2,x+a+1,y+b,w=2)
  line(6,x+a,y+b,x+a+2,y+b)
 # pack, torso, helmet
 box(2,hx-3,y-6,hx-1,y-2)
 line(5,hx,y-6,x,y,w=3)
 box(4,hx-1,y-9,hx+2,y-7);dot(0,hx+2,y-8)
 box(7,hx-2,y-10,hx+2,y-9);line(7,hx-1,y-11,hx+1,y-11);dot(7,hx+3,y-9);dot(8,hx-1,y-10)
 if n<13:
  line(4,hx,y-5,hx+5,y-5-reach,hx+8,y-8-reach,w=2)
  line(5,hx,y-5,hx+3-reach*2,y-7,hx+6-reach*3,y-9,w=2)
 else:
  line(4,hx,y-5,x+2,y-3,x,y-6,w=2)
  if 30<=n<43:
   wave=round(2*math.sin((n-30)*1.05))
   line(5,hx,y-5,hx+4,y-6,hx+6+wave,y-10,w=2)
  else:line(5,hx,y-5,hx-3,y-2,hx-2,y+1,w=2)
 box(7,x-2,y-1,x+2,y);dot(6,x+2,y)
def packed(row):
 # Runs of one digit: the digit, then a character whose code is 32 more
 # than the run's length, at most 94.
 out=[];i=0
 while i<len(row):
  j=i
  while j<len(row) and row[j]==row[i] and j-i<94:j+=1
  out.append(row[i]+chr(32+j-i));i=j
 return ''.join(out)
def make():
 here=Path(__file__).parent
 for name,fun in [('Ascent',climb),('Catch',catch)]:
  raw=[]
  for t in range(66):
   new();fun(t)
   raw.append(chr(10).join(packed(''.join(str(im.getpixel((x,y))) for x in range(CW))) for y in range(CH)))
  (here/(name+'.txt')).write_text((chr(10)*2).join(raw)+chr(10))
make()
