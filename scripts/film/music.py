import numpy as np, soundfile as sf, sys
from scipy.signal import butter, sosfilt, sosfiltfilt, fftconvolve, resample_poly
SR=48000; BEAT=.5; S16=.125; BAR=2.0; N=int(104*SR); rng=np.random.default_rng(7)
f0=lambda m:440*2**((m-69)/12)
T=lambda s:np.arange(int(round(s*SR)))/SR
def flt(x,fc,kind,o=2): return sosfilt(butter(o,fc,kind,fs=SR,output='sos'),x,axis=0)
# ---- wavetables: a saw/triangle seen through a resonant 24 dB low pass, 64 cutoffs
TS=4096; LV=np.geomspace(1,600,64); ph=np.arange(TS)/TS
def table(kind,q):
    k=np.arange(1,601); a=1/k if kind=='saw' else np.where(k%2,1/k**2*(-1.0)**((k-1)//2),0)
    out=[]
    for c in LV:
        w=k/c; g=1/np.sqrt((1-w**2)**2+(w/q)**2)/np.sqrt(1+w**4)
        sp=np.zeros(TS//2+1,complex); sp[1:601]=-1j*a*g*TS/2*.6; out.append(np.fft.irfft(sp,TS))
    return np.array(out)
SAW=table('saw',1.0); SAWR=table('saw',1.6); TRI=table('tri',.8)
def osc(tab,freq,cut,phase=0.,n=None):
    n=n or len(cut); fr=np.broadcast_to(freq,(n,)); p=(phase+np.cumsum(fr)/SR)%1*TS
    c=np.clip(np.minimum(cut,17000)/fr,1,600); l=np.log(c)/np.log(600)*63
    li=np.minimum(l.astype(int),62); lf=l-li; pi=p.astype(int)%TS; pf=p-np.floor(p); pj=(pi+1)%TS
    a=tab[li,pi]*(1-pf)+tab[li,pj]*pf; b=tab[li+1,pi]*(1-pf)+tab[li+1,pj]*pf
    return a*(1-lf)+b*lf
def bus(): return np.zeros((N,2))
def put(b,x,t,g=1.,pan=0.):
    i=int(round(t*SR)); 
    if i>=N: return
    if x.ndim==1:
        a=(pan+1)*np.pi/4; x=np.stack([x*np.cos(a),x*np.sin(a)],1)*1.2
    x=x[:N-i]; b[i:i+len(x)]+=x*g
def adsr(n,a,r,curve=1.):
    e=np.ones(n); A=max(1,int(a*SR)); R=max(1,int(r*SR)); A=min(A,n//2); R=min(R,n//2)
    e[:A]=np.sin(np.linspace(0,np.pi/2,A))**2; e[-R:]*=np.cos(np.linspace(0,np.pi/2,R))**2; return e
# ---- harmony: (bass, voiced chord), every voice moves by a step or stays
Am=(33,[57,60,64,67,71]); F=(29,[57,60,64,67,69]); C=(36,[55,60,62,64,71-0]); Em=(28,[55,59,62,64,67])
C=(36,[55,60,62,64,67]); G=(31,[55,59,62,64,69]); Dm=(26+12,[53,57,60,64,69]); E7=(28,[56,59,62,64,68]); Es=(28,[57,59,62,64,69])
A=(33,[57,61,64,69,71]); D=(26+12,[54,57,62,64,69])
CH={}
for b in range(4,48): CH[b]=[Am,F,C,Em][b%4]
for b in range(4): CH[b]=[Am,Am,F,Es][b]
for i,c in enumerate([F,G,Am,C]): CH[20+i]=c
for i,c in enumerate([Dm,F,Am,G]): CH[24+i]=c
for i,c in enumerate([F,C,G,Dm,Am,F,G]): CH[33+i]=c
for i,c in enumerate([F,F,G,E7]): CH[40+i]=c
for b in range(48,52): CH[b]=A
sec=lambda b:('hook' if b<4 else 'drop' if b<7 else 'read' if b<14 else 'arp' if b<20 else 'bright' if b<24 else 'vary' if b<28 else 'full' if b<33 else 'break' if b<40 else 'build' if b<44 else 'big' if b<48 else 'end')
pad,arp,lead,bass,sub,kick,clap,hats,perc,fxb=[bus() for _ in range(10)]
# ---- pads
def pad_chord(notes,dur,c0,c1,n=5):
    t=T(dur+.5); L=len(t); out=np.zeros((L,2)); cut=np.geomspace(c0,c1,L)*(1+.12*np.sin(2*np.pi*.37*t+rng.random()*6))
    for m in notes:
        for v in range(n):
            det=(v-(n-1)/2)*7.5/(n-1)*2; pan=((v*2)%n-(n-1)/2)/((n-1)/2)*.75
            fr=f0(m)*2**((det+1.6*np.sin(2*np.pi*(.21+.05*v)*t+v))/1200)
            x=osc(SAW if v%2 else TRI,fr,cut,rng.random())*(1. if v%2 else 1.9)
            a=(pan+1)*np.pi/4; out[:,0]+=x*np.cos(a); out[:,1]+=x*np.sin(a)
    return out*adsr(L,.18,.5)[:,None]/(len(notes)*n)**.5
PC={'hook':(260,420,.5),'drop':(1500,2600,.95),'read':(1500,2400,1.1),'arp':(1200,2000,.8),'bright':(2200,3800,.9),'vary':(1500,2600,.9),'full':(1800,3100,.95),'break':(1100,2400,.95),'build':(700,900,.9),'big':(2800,4600,1.05)}
for b in range(0,48):
    s=sec(b); c0,c1,g=PC[s]
    if s=='build': c0,c1=900*1.6**(b-40),900*1.6**(b-39)
    if s=='hook': c0,c1=200*1.35**b,200*1.35**(b+1)
    n=CH[b][1]; put(pad,pad_chord(n if s!='hook' else n[:3],2.0,c0,c1),b*BAR,g)
z=pad_chord([45,52,57,61,64,69,71],5.6,5000,600); put(pad,z*np.exp(-np.arange(len(z))/SR/1.9)[:,None],96,1.5)
# ---- plucks
def pluck(m,dur=.5,bright=3000,tab=SAWR,vel=1.,dec=.16):
    t=T(dur); e=np.exp(-t/dec); cut=180+bright*vel*np.exp(-t/(dec*.55))+f0(m)*1.2
    x=osc(tab,f0(m)*2**(4/1200),cut,0.)+osc(tab,f0(m)*2**(-4/1200),cut,.35)
    return x*e*adsr(len(t),.002,.03)*vel
PAT=[0,2,4,1,3,5,2,4, 0,3,5,2,4,1,3,5]
AR={'hook':0,'read':.42,'arp':.75,'bright':.85,'vary':.7,'full':.55,'break':.85,'build':.8,'big':.75}
for b in range(48):
    g=AR.get(sec(b),0)
    if not g: continue
    ch=CH[b][1]; notes=[m+12 for m in ch]+[ch[0]+24]
    for s in range(16):
        if sec(b)=='break' and s%2 and b<37: continue
        if sec(b)=='read' and s not in(0,3,6,8,11,14): continue
        v=(.95 if s%4==0 else .62+.2*((s*5)%3)/2)
        br={'break':1500+350*(b-33),'build':2600*1.3**(b-40)}.get(sec(b),4200)
        put(arp,pluck(notes[PAT[s]],.42,br,SAWR,v,.12),b*BAR+s*S16+(.012 if s%2 else 0),g*.5,.35*(-1)**s)
# ---- motif: a singing, slightly glided lead with bell on top
MO=[[(0,76,3),(3,79,3),(6,81,8)],[(0,84,3),(3,81,3),(6,79,4),(10,76,6)],[(0,76,3),(3,79,3),(6,81,8)],[(0,83,3),(3,79,3),(6,76,4),(10,74,6)]]
MB=[[(0,81,3),(3,79,3),(6,76,8)],[(0,83,3),(3,79,3),(6,74,8)],[(0,84,3),(3,83,3),(6,81,4),(10,79,6)],[(0,79,3),(3,76,3),(6,79,10)]]
MV=[[(0,77,6),(6,76,4),(10,74,6)],[(0,81,6),(6,79,4),(10,77,6)],[(0,76,3),(3,79,3),(6,81,8)],[(0,83,6),(6,81,4),(10,79,6)]]
def note(m,dur,bright,prev=None,soft=False):
    t=T(dur+.22); n=len(t); fr=f0(m)*np.ones(n)
    if prev: fr*=2**((prev-m)/12*np.exp(-t/.018))
    fr*=2**(6*np.sin(2*np.pi*5.1*t)*np.clip(t/.5-.3,0,1)/1200)
    cut=f0(m)*1.1+1.8*bright*(.35+.65*np.exp(-t/.22))
    x=sum(osc(SAW,fr*2**(d/1200),cut,p) for d,p in((-7,0),(0,.3),(7,.7)))/2.2+.9*osc(TRI,fr,cut)
    bell=np.sin(2*np.pi*f0(m)*2*t+1.1*np.exp(-t/.1)*np.sin(2*np.pi*f0(m)*4*t))*np.exp(-t/.28)*.35
    e=adsr(n,.006,.22)*(.55+.45*np.exp(-t/.35)); return (x*e*(.35 if soft else 1)+bell*adsr(n,.002,.1))
def motif(b,bars,g,br,up=0,soft=False):
    prev=None
    for s,m,l in bars: put(lead,note(m+up,l*S16*.95,br,prev,soft),b*BAR+s*S16,g); prev=m+up
for b in range(4,7): motif(b,MO[b%4],.62,1900)
for b in (12,13): motif(b,MO[b%4],.3,900,0,True)
for b in range(16,20): motif(b,MO[b%4],.34,900,0,True)
for b in range(20,24): motif(b,MB[b-20],.5,1700)
for b in range(24,28): motif(b,MV[b-24],.46,1500)
for b in range(28,33): motif(b,MO[b%4],.62,2000)
for b in (35,36): motif(b,MO[b-35],.32,700,0,True)
for b in range(44,48): motif(b,MO[b%4],.6,2300); motif(b,MO[b%4],.2,2300,12,True)
for s,m,l in[(0,81,3),(3,85,3),(6,88,14)]: put(lead,note(m,l*S16+.1,1900),96+s*S16,.5)
# ---- bass
def bnote(m,dur,br):
    t=T(dur); fr=f0(m)*np.ones(len(t)); cut=70+f0(m)+br*np.exp(-t/.09)
    return (osc(SAWR,fr*1.003,cut)+osc(SAWR,fr*.997,cut,.4))*adsr(len(t),.004,.03)*(.5+.5*np.exp(-t/.2))
def sn(m,dur): t=T(dur); return np.sin(2*np.pi*f0(m)*t)*adsr(len(t),.008,.05)
for b in range(48):
    s=sec(b); r=CH[b][0]
    if s=='hook':
        if b<3 or True:
            for k in range(0,16,2 if b>1 else 4):
                if b==3 and k>=14: continue
                put(sub,sn(r,.2)*np.exp(-T(.2)/.09),b*2+k*S16,.55)
        continue
    if s=='break':
        put(sub,sn(r,1.9),b*2,.42); continue
    if s=='build':
        for k in range(0,16,2):
            put(sub,sn(r,.2),b*2+k*S16,.4); put(bass,bnote(r+12,.2,250*1.5**(b-40)),b*2+k*S16,.35)
        continue
    rh={'read':[(0,3,0),(6,2,0),(10,3,0)],'arp':[(0,3,0),(3,3,0),(6,2,0),(10,3,0),(14,2,12)]}.get(s,[(0,2,0),(3,2,0),(6,2,12),(8,2,0),(11,2,0),(14,2,12)])
    for k,l,o in rh:
        put(sub,sn(r,l*S16*.95),b*2+k*S16,.6)
        put(bass,bnote(r+12+o,l*S16*.95,{'read':420,'arp':520,'bright':800,'big':1000}.get(s,750)),b*2+k*S16,.5)
put(sub,sn(33,2.5)*np.exp(-T(2.5)/.9),96,.75)
# ---- drums
def mkkick(soft=False):
    t=T(.36); p=np.cumsum(49+170*np.exp(-t/.018)+(0 if soft else 700)*np.exp(-t/.0028))/SR
    x=np.sin(2*np.pi*p)*np.exp(-t/.13)*adsr(len(t),.0008,.06)
    c=flt(rng.standard_normal(len(t)),[2500,9000],'band')*np.exp(-t/.003)*(0 if soft else .22)
    return np.tanh(1.5*(x+c))/1.1
K=mkkick(); KS=flt(mkkick(True),2500,'low')
def mkclap():
    t=T(.3); e=sum(np.where(t>=d,np.exp(-(t-d)/a),0)*g for d,a,g in((0,.004,.6),(.011,.004,.7),(.021,.005,.8),(.03,.075,1)))
    x=np.stack([flt(rng.standard_normal(len(t)),[900,6500],'band') for _ in(0,1)],1); m=x.mean(1,keepdims=True)
    body=np.sin(2*np.pi*190*t)*np.exp(-t/.05)*.35
    return (m*.8+x*.35)*e[:,None]*adsr(len(t),.0005,.08)[:,None]+body[:,None]
CLS=[mkclap() for _ in range(3)]
def mkhat(d,lo=7500):
    t=T(d*5); x=flt(rng.standard_normal(len(t)),[lo,14500],'band'); m=sum(np.sign(np.sin(2*np.pi*f*t+i)) for i,f in enumerate((3137,4211,5347,6121,7411)))
    return (x*.7+flt(m,8000,'high')*.12)*np.exp(-t/d)*adsr(len(t),.0008,.01)
HS=[mkhat(.018+.004*i) for i in range(5)]; OH=[mkhat(.09,6500) for _ in range(2)]
def shaker(): t=T(.1); return flt(rng.standard_normal(len(t)),[4500,11000],'band')*np.sin(np.pi*t/.1)**3
def rim(f): t=T(.09); return np.sin(2*np.pi*f*t+2*np.exp(-t/.01))*np.exp(-t/.016)*adsr(len(t),.0008,.02)
hits=[]
def k(t,g,soft=False): put(kick,KS if soft else K,t,g); hits.append((t,g*(.55 if soft else 1)))
for b in range(48):
    s=sec(b); t0=b*2
    if s=='hook':
        for i in range(16):
            if b==3 and i>=14: break
            put(hats,HS[i%5],t0+i*S16,(.16+.12*b/3)*(1 if i%4==0 else .5),.3*(-1)**i)
        if b in(1,3): put(perc,rim(820),t0+.75,.25,-.4); 
        put(perc,rim(610),t0+1.25,.22,.4) if b<3 else None
        continue
    if s=='break':
        for i in(0,2): k(t0+i*.5,.42,True)
        for i in range(0,16,2): put(hats,HS[i%5],t0+i*S16,.1*(1 if i%4 else .6),.25)
        if b==39: put(perc,rim(610),t0+1.5,.3,.3); put(perc,rim(820),t0+1.75,.35,-.3)
        continue
    if s=='build':
        for i in range(4): k(t0+i*.5,.7) if b<43 or i<3 else None
        div={40:4,41:4,42:2,43:1}[b]
        for i in range(0,16,div):
            if b==43 and i>=14: break
            p=((b-40)*16+i)/64; put(clap,CLS[i%3]*(.6 if i%2 else 1),t0+i*S16,.08+.3*p**1.5)
        for i in range(16):
            if b==43 and i>=14: break
            put(hats,HS[i%5],t0+i*S16,.14+.1*(b-40)/3,.2*(-1)**i)
        continue
    kg={'read':.72,'arp':.9}.get(s,1.)
    fill=b in(6,13,19,23,27,32,47)
    for i in range(4):
        if fill and i==3: continue
        k(t0+i*.5,kg)
    if b%4==3 and s in('drop','full','big','bright'): k(t0+1.375-.0,.5)
    for i in(1,3): put(clap,CLS[(b+i)%3],t0+i*.5,.3 if s=='read' else .42)
    if fill:
        for j,(q,g) in enumerate(((12,.2),(13,.25),(14,.33),(15,.42))): put(clap,CLS[j%3],t0+q*S16,g*.8)
        put(perc,rim(720),t0+1.625,.3,.4); put(perc,rim(540),t0+1.875,.35,-.4)
    for i in range(16):
        sw=.016 if i%2 else 0; v=(.5 if i%4==0 else .78 if i%4==2 else .34)*(1+.16*rng.standard_normal())
        g={'read':.17,'arp':.22}.get(s,.27)
        if s=='read' and i%2: continue
        put(hats,HS[(i*3+b)%5],t0+i*S16+sw,g*v,.22*(-1)**(i//2))
        if s!='read': put(hats,shaker(),t0+i*S16+sw-.03 if t0+i*S16>.1 else 0,.05*(1.4 if i%4==2 else .7),-.35)
    if s not in('read',):
        for i in range(4): put(hats,OH[i%2],t0+i*.5+.25,.13 if s=='arp' else .19,.1)
    if s in('arp','vary','full','big'):
        for q,f,p in((3,820,-.5),(6,610,.5),(11,820,-.5)): put(perc,rim(f),t0+q*S16,.16,p)
k(96,1.1)
# ---- risers, downlifters, crash
def noise_sweep(d,a,b,up=True):
    t=T(d); n=len(t); out=np.zeros((n,2)); x=rng.standard_normal((n,2)); hop=2048; w=np.hanning(hop*2+1)[:-1]
    xp=np.pad(x,((hop,hop*2),(0,0))); o=np.zeros_like(xp); fr=np.fft.rfftfreq(hop*2,1/SR)
    for i in range(0,n+hop,hop):
        c=a*(b/a)**min(1,i/n); g=np.exp(-(np.log((fr+1)/c)/.55)**2)
        o[i:i+2*hop]+=np.fft.irfft(np.fft.rfft(xp[i:i+2*hop]*w[:,None],axis=0)*g[:,None],axis=0)
    o=o[hop:hop+n]; o/=np.abs(o).max(); e=(t/d)**2.2 if up else np.exp(-t/(d*.28)); return o*e[:,None]*adsr(n,.004,.01)[:,None]
def crash(d=2.6): t=T(d); x=flt(rng.standard_normal((len(t),2)),[3500,13000],'band'); return x*(np.exp(-t/.5)*adsr(len(t),.001,.3))[:,None]
put(fxb,noise_sweep(1.75,300,6500),6,.42); put(fxb,noise_sweep(3.75,250,7000),84,.45)
for t in(12.,26.5,38.5,54.5,): put(fxb,noise_sweep(1.5 if t>13 else 2.,500,5000),t,.15)
for t,g in((8,.22),(28,.12),(40,.16),(56,.2),(88,.26),(96,.26)): put(fxb,crash(),t,g)
for t in(14,66): put(fxb,noise_sweep(2.5,4000,250,False),t,.2)
tt=T(1.75); p=np.cumsum(f0(45)*2**(tt/1.75))/SR; put(fxb,flt(np.sin(2*np.pi*p)+.4*np.sin(4*np.pi*p),2500,'low')*(tt/1.75)**2.5*adsr(len(tt),.01,.01),6,.16)
# ---- space
def ir(d,lo,hi,pre=.012):
    t=T(d); x=rng.standard_normal((len(t),2))*(10**(-3*t/d))[:,None]; x=flt(flt(x,hi,'low',1),lo,'high'); x*=adsr(len(t),.006,.05)[:,None]
    late=flt(x,2200,'low',1); m=np.clip(t/d*1.6,0,1)[:,None]; x=x*(1-m)+late*m; x/=np.sqrt((x**2).sum(0)); return np.pad(x,((int(pre*SR),0),(0,0)))
HALL=ir(2.6,220,6500,.02); ROOM=ir(.55,350,8000,.004)
wet=lambda x,h:np.stack([fftconvolve(x[:,c],h[:,c])[:N] for c in(0,1)],1)
def pingpong(x,d,fb,n=7):
    o=np.zeros_like(x); m=x.mean(1); m=flt(flt(m,350,'high'),4200,'low')
    for i in range(1,n):
        j=int(d*i*SR); o[j:,i%2]+=m[:N-j]*fb**i; o[j:,1-i%2]+=m[:N-j]*fb**i*.25
    return o
# ---- sidechain
duck=np.ones(N); L=int(.34*SR); sh=1-np.cos(np.clip(np.arange(L)/L,0,1)*np.pi/2)**1.6
for t,g in hits:
    i=int(t*SR); e=min(N,i+L); duck[i:e]=np.minimum(duck[i:e],1-min(1,g)*(1-sh[:e-i]))
# smooth the edge so ducking itself makes no click
w=int(.003*SR); duck=np.convolve(np.pad(duck,(w,w),'edge'),np.hanning(w*2+1)/np.hanning(w*2+1).sum(),'same')[w:-w]
D=lambda a:(1-a+a*duck)[:,None]
pad=flt(pad,160,'high'); lead=flt(lead,260,'high'); arp=flt(arp,240,'high'); bass=flt(bass,85,'high'); hats=flt(hats,5000,'high'); clap=flt(clap,170,'high')
arp=arp+.5*pingpong(arp,.375,.52); ld=lead+.3*pingpong(lead,.375,.42)
sat=lambda x,d:np.tanh(x*d)/d
G=dict(pad=.30,arp=.52,lead=.27,bass=.40,sub=.30,kick=.70,clap=.92,hats=1.0,perc=.8,fx=.8)
dry=(pad*D(.72)*G['pad']+arp*D(.35)*G['arp']+ld*D(.3)*G['lead']+sat(bass*G['bass'],1.4)*D(.85)+sat(sub*G['sub'],1.2)*D(.92)
     +kick*G['kick']+clap*G['clap']+hats*G['hats']+perc*G['perc']+fxb*G['fx'])
hall=wet(pad*G['pad']*.32+arp*G['arp']*.3+lead*G['lead']*.42+perc*G['perc']*.3+fxb*G['fx']*.25,HALL)*D(.45)
mix=dry+hall*1.0+wet(clap*G['clap']+.12*hats,ROOM)*.45
if len(sys.argv)>1: np.savez(sys.argv[1],**{k:(v*G[g]).astype('f4') for k,v,g in(('pad',pad,'pad'),('arp',arp,'arp'),('lead',ld,'lead'),('bass',bass,'bass'),('sub',sub,'sub'),('kick',kick,'kick'),('clap',clap,'clap'),('hats',hats,'hats'))})
# ---- section balance
# silence before the drops
for a,b in((7.75,8.),(87.75,88.)):
    i,j=int(a*SR),int(b*SR); f=int(.03*SR); g=np.zeros(j-i); g[:f]=np.cos(np.linspace(0,np.pi/2,f))**2; h=int(.002*SR); mix[i:j]*=g[:,None]
# ---- master: mono lows, tilt, glue, limit
lo=sosfiltfilt(butter(2,130,'low',fs=SR,output='sos'),mix,axis=0); mix=mix-lo+lo.mean(1,keepdims=True)
mix=flt(mix,26,'high')
F_=np.fft.rfftfreq(N,1/SR)
def eq(x,bands):
    g=np.zeros(len(F_)); 
    for f,db,o in bands: g+=db*np.exp(-(np.log2((F_+1)/f)/o)**2)
    return np.fft.irfft(np.fft.rfft(x,axis=0)*(10**(g/20))[:,None],N,axis=0)
mix=eq(mix,[(50,-2,.6),(280,-2,.8),(2200,2.,1.),(5500,2.,1.),(12000,3.5,1.)])
env=np.sqrt(np.maximum(fftconvolve((mix**2).mean(1),np.hanning(int(.12*SR))/np.hanning(int(.12*SR)).sum(),'same'),1e-12))
mix*=10**((-15-20*np.log10(np.sqrt((mix[8*SR:66*SR]**2).mean())))/20); th=10**(-15/20); gr=np.where(env>th,(env/th)**(-.3),1); mix*=gr[:,None]
pts=[(0,1),(7.6,1.5),(8,.3),(13.9,.3),(14.1,.3),(27.8,.3),(28,-.4),(40,0),(56,.2),(66,.2),(66.2,-1.8),(74,-1.8),(80,-1.2),(87.7,.3),(88,1.2),(96,1.2),(96.4,.5),(104,.5)]
mix*=10**(np.interp(np.arange(N)/SR,*zip(*pts))/20)[:,None]
import pyloudnorm as pyln
TARGET=-17.; m=pyln.Meter(SR); g=1.
for _ in range(5):
    y=np.tanh(mix*g*1.05)/1.05; up=np.abs(resample_poly(y,4,1,axis=0)).max(1)[:N*4].reshape(-1,4).max(1); c=10**(-1.8/20)
    need=np.minimum(1,c/np.maximum(up,1e-9)); from scipy.ndimage import minimum_filter1d
    a=int(.004*SR); need=minimum_filter1d(need,2*a+1); need=np.convolve(np.pad(need,(a,a),'edge'),np.hanning(2*a+1)/np.hanning(2*a+1).sum(),'same')[a:-a]
    out=y*need[:,None]; l=m.integrated_loudness(out); g*=10**((TARGET-l)/20)
f=np.ones(N); i=int(100.2*SR); f[i:]=np.cos(np.linspace(0,np.pi/2,N-i))**2; f[-int(.1*SR):]=0; f[:240]=np.linspace(0,1,240)
out*=f[:,None]; out-=out.mean(0)*f[:,None]*N/f.sum(); 
sf.write('music.wav',out.astype('f4'),SR,subtype='PCM_24'); print('limiter min gain dB',20*np.log10(need.min()),'loudness',l)
