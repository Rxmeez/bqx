"""Keys, whooshes, hits and the printer, for mix.py. Writes sfx/*.wav."""
import numpy as np, soundfile as sf, subprocess, os
from scipy.signal import butter,sosfilt,resample_poly
from fractions import Fraction
SR=48000; A=os.path.join(os.environ.get('SFX') or os.path.expanduser('~/.claude/skills/media-use/audio/assets/sfx'),''); rng=np.random.default_rng(3)
def rd(n): 
    b=subprocess.run(['ffmpeg','-v','error','-i',A+n+'.mp3','-ac','2','-ar','48000','-f','f32le','-'],capture_output=True,check=True).stdout
    return np.frombuffer(b,'f4').reshape(-1,2).astype(float)
def trim(x,lo=-46,tail=-58):
    e=np.abs(x).max(1); p=e.max(); i=np.argmax(e>p*10**(lo/20)); j=len(e)-np.argmax(e[::-1]>p*10**(tail/20)); return x[max(0,i-48):j]
def pitch(x,st): f=Fraction(2**(-st/12)).limit_denominator(200); return resample_poly(x,f.numerator,f.denominator,axis=0)
def wr(n,x,peak=-6,fo=.02):
    x=x-x.mean(0); a=48; b=min(int(fo*SR),len(x)//3); x[:a]*=np.linspace(0,1,a)[:,None]; x[-b:]*=np.cos(np.linspace(0,np.pi/2,b))[:,None]**2
    x*=10**(peak/20)/np.abs(x).max(); sf.write(f'sfx/{n}.wav',x,SR,subtype='PCM_24')
    e=np.abs(x).max(1); print(f'{n:14}{len(x)/SR:6.3f}s peak at {e.argmax()/SR:.3f}s rms {20*np.log10(np.sqrt((x**2).mean())):.1f} onset {np.argmax(e>e.max()*.1)/SR*1000:.0f}ms')
k=trim(rd('key-press')); c=trim(rd('click-soft'))
wr('key1',k.copy()); wr('key2',pitch(k,-1.5)); wr('key3',pitch(c,1))
wr('whoosh1',trim(rd('whoosh-short'))); wr('whoosh2',pitch(trim(rd('whoosh')),-3.5)); wr('whoosh3',trim(rd('whoosh-cinematic')),fo=.3)
z=trim(rd('impact-bass-1')); wr('impact',z*np.exp(-np.arange(len(z))/SR/.45)[:,None],fo=.3); z=rd('riser'); e=np.sqrt(np.convolve((z**2).mean(1),np.ones(4800)/4800,'same')); print('riser rms by 0.5 s',(20*np.log10(e[::24000]+1e-6)).round()); wr('riser',trim(z),fo=.03); wr('pop',trim(rd('pop'),-22)); wr('click',trim(rd('click')))
def printer(d):
    n=int(d*SR); t=np.arange(n)/SR; o=np.zeros(n); nz=rng.standard_normal(n); fl=lambda x,a,b,q=1:sosfilt(butter(q,[a,b],'band',fs=SR,output='sos'),x)
    hi=fl(nz,1500,4800); lo=fl(nz,350,1100); g=np.zeros(n); q=0.
    while q<d-.03:                       # one burst for each dot line; text rows alternate with gaps
        row=(q%.115)<.088; a=(.75+.25*rng.random())*(1. if row else .22); i=int(q*SR); m=min(n-i,int(.019*SR)); u=np.arange(m)/SR
        g[i:i+m]+=a*(1-np.exp(-u/.0007))*np.exp(-u/.0055); q+=1/45*(1+.02*rng.standard_normal())
    fr=1+.02*np.sin(2*np.pi*3*t); p=2*np.pi*np.cumsum(180*fr)/SR; hum=np.sin(p)+.5*np.sin(2*p+.4)+.25*np.sin(3*p)+.12*np.sin(5*p)
    o=(hi*.9+lo*.8)*g*3+.055*hum+.03*fl(nz,700,2500)
    e=np.clip(t/.012,0,1)*np.clip((d-t)/.035,0,1); o=sosfilt(butter(1,6500,fs=SR,output='sos'),np.tanh(o*e*1.3))
    r=np.roll(o,int(.0004*SR)); r[:30]=0; return np.stack([o,.85*r+.15*o],1)
wr('printer-long',printer(1.0),fo=.01); wr('printer-short',printer(.4),fo=.01)
