import os,pickle,random,re,sys,time,numpy as np,torch,torch.nn as nn,torch.nn.functional as F
torch.set_num_threads(7); torch.manual_seed(1); random.seed(1); np.random.seed(1)
D=os.environ.get("TITLE_DATA",".")+"/"; HERE=os.path.dirname(os.path.abspath(__file__)); L=80; V=512
SUF=[""]*10+[" - YouTube"," - Brave"," - Google Chrome"," | Facebook"," - Google Search"," (Spotify)"," (Brave)"," - VLC media player"," - Mozilla Firefox"," - Discord"," - Trang web"," | Reddit"," - mpv"," - Microsoft Edge"]
def cid(c):
    o=ord(c); return o if o<128 else 128+((o*40503)&0xffff)%384
def enc(t):
    v=[cid(c) for c in t.lower()[:L]]; return v+[0]*(L-len(v))
def encs(ts): return np.array([enc(t) for t in ts],dtype=np.int16)
TAG="MV,Official MV,Official Video,OFFICIAL MV,Music Video,Official Audio,Lyrics,Lyric Video,LIVE,4K,HD,Full,Cover,歌ってみた,踊ってみた,初音ミク,重音テト,GUMI,オリジナル,オリジナル曲,オリジナルMV,公式,中文字幕,Vietsub,Remix,PV,ENG SUB,1 Hour,3DMV,Trailer,Reupload,2024,2025,New,VOCALOID,実況,切り抜き,作業用BGM,プロセカ".split(",")
WRAP=["【{g}】{t}","【{g}】 {t}","[{g}] {t}","({g}) {t}","{t}【{g}】","{t} [{g}]","{t} ({g})","{t} / {g}","{t}／{g}","『{t}』{g}","「{t}」","【{g}】{t}【{h}】","{g}「{t}」","{t} | {g}","{t} feat. {g}","{t} ft. {g} {h}","≪{g}≫ {t}","〖{g}〗{t}","★{t}★","{t} ♪","♡{t}♡"]
SYM="♥☆★♪→♂♀・！？（）「」『』【】〜…✨🔥♡×＋&+~◆■●|/／：；。、—–’‘“”"
def aug(t):
    if random.random()<.3: t=random.choice(WRAP).format(t=t,g=random.choice(TAG),h=random.choice(TAG))
    if random.random()<.15:
        for _ in range(random.randint(1,3)): i=random.randint(0,len(t)); t=t[:i]+random.choice(SYM)+t[i:]
    if random.random()<.06: i=random.randint(0,len(t)); t=t[:i]+chr(random.randint(0x2000,0x9fff))+t[i:]
    if random.random()<.06: t=t.replace(" ",random.choice("_-."))
    if random.random()<.12: t=t[:random.randint(max(12,len(t)//2),max(13,len(t)))]
    return t+random.choice(SUF)
class FQ(torch.autograd.Function):
    @staticmethod
    def forward(c,x,s,lo,hi): return torch.clamp(torch.round(x/s),lo,hi)*s
    @staticmethod
    def backward(c,g): return g,None,None,None
class Net(nn.Module):
    def __init__(s):
        super().__init__(); s.e=nn.Embedding(V,32); nn.init.normal_(s.e.weight,0,.3)
        s.c=nn.ModuleList([nn.Conv1d(32,64,3,padding=1),nn.Conv1d(64,64,3,padding=1),nn.Conv1d(64,64,3,padding=1)]); s.o=nn.Linear(64,1)
        s.register_buffer("a",torch.zeros(3)); s.q=False
    def w(s,w): return FQ.apply(w,w.detach().abs().max()/127,-127,127) if s.q else w
    def forward(s,x):
        h=s.w(s.e.weight)[x].transpose(1,2)
        for i,c in enumerate(s.c):
            h=F.relu(F.conv1d(h,s.w(c.weight),c.bias,padding=1))
            if s.training:
                with torch.no_grad():
                    m=torch.quantile(h[:64].flatten()[::7],.9995); s.a[i]=m if s.a[i]==0 else s.a[i]*.99+m*.01
            if s.q: h=FQ.apply(h,s.a[i]/127,0,127)
            h=F.max_pool1d(h,2) if i<2 else h.amax(2)
        if s.training: h=F.dropout(h,.1)
        return F.linear(h,s.w(s.o.weight),s.o.bias)[:,0]
def fit(net,X,Y,W,epochs,lr,bs=512):
    opt=torch.optim.AdamW(net.parameters(),lr,weight_decay=1e-3); n=len(X); steps=epochs*(n//bs); sch=torch.optim.lr_scheduler.OneCycleLR(opt,lr,total_steps=steps+1,pct_start=.15); net.train()
    for e in range(epochs):
        p=torch.randperm(n); tot=0
        for i in range(0,n-bs+1,bs):
            j=p[i:i+bs]; l=(F.binary_cross_entropy_with_logits(net(X[j]),Y[j],reduction="none")*W[j]).mean(); opt.zero_grad(); l.backward(); opt.step(); sch.step(); tot+=l.item()
        print(f"  epoch {e} loss {tot/(n//bs):.4f}",flush=True)
@torch.no_grad()
def score(net,ts):
    net.eval(); X=torch.from_numpy(encs(ts)).long(); return torch.cat([net(b) for b in X.split(4096)]).numpy()
def pack(pos,neg,wneg=1.):
    X=torch.from_numpy(encs([aug(t) for t in pos]+[aug(t) for t in neg])).long()
    Y=torch.cat([torch.ones(len(pos)),torch.zeros(len(neg))]); W=torch.cat([torch.ones(len(pos)),torch.full((len(neg),),wneg)]); return X,Y,W
terms=set(open(HERE+"/../../firmware-rs/net/src/guard_terms.txt",encoding="utf-8").read().split("\n"))
listed=lambda t:any(w in terms for w in re.findall(r"[^\W_]+",t.lower()))
def report(net,pos,held,tag):
    sp=score(net,pos); l=np.array([listed(t) for t in pos]); sn={k:score(net,v) for k,v in held.items()}; al=np.concatenate(list(sn.values()))
    print(f"[{tag}] adult titles {len(pos)}, with a listed word {l.mean():.0%}")
    for f in (.01,.003,.001):
        th=np.quantile(al,1-f); worst=sorted(((float((v>th).mean()),k) for k,v in sn.items()),reverse=True)[:4]
        print(f"  wrong {f:.1%} thr {th:.2f}: caught all {(sp>th).mean():.1%}, without listed word {(sp[~l]>th).mean():.1%}, word list+net {(l|(sp>th)).mean():.1%} | worst "+", ".join(f"{k} {v:.1%}" for v,k in worst))
def split(neg):
    tr,te=[],{}
    for k,v in neg.items(): n=max(200,len(v)//12); te[k]=v[:n]; tr+=v[n:]
    return tr,te
if __name__=="__main__":
    t0=time.time(); d=pickle.load(open(D+"data.pkl","rb")); tr,te=split(d["neg"])
    net=Net(); print("weights",sum(p.numel() for p in net.parameters()))
    ph=d["ph"][:150000]; fit(net,*pack(ph,tr[:]),epochs=2,lr=4e-3); print("sec",round(time.time()-t0))
    report(net,d["xv"][:10000],te,"trained on site A, tested on site B"); torch.save(net.state_dict(),"a.pt")
