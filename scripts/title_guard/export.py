"""Trains the final network on both sites, turns it into 8-bit numbers and writes guard_net.bin, vec.json."""
import numpy as np,pickle,random,time,torch
from train import D,Net,encs,fit,listed,pack,report,score,split
import json,struct,everyday
t0=time.time(); d=pickle.load(open(D+"data.pkl","rb")); d["neg"]["everyday"]=everyday.make(60000); n=d["neg"]; cj=[x for k in("wiki_ja","say_jpn","wiki_zh","say_cmn","wiki_ko","say_kor") for x in n[k]]
ar=[s.split(" - ")[-1] for s in n["song"][:20000]]+["初音ミク","重音テト","GUMI","鏡音リン","鏡音レン","Hatsune Miku","Kasane Teto","Megurine Luka","KAFU","v flower"]*300
n["short_cjk"]=everyday.short(cj,ar,45000); tr,te=split(n)
a=Net(); a.load_state_dict(torch.load("a.pt"))
hold={"site A":d["ph"][-10000:],"site B":d["xv"][:10000]}
pos=d["ph"][:200000]+d["xv"][10000:160000]; s=score(a,pos); keep=[t for t,v in zip(pos,s) if v>-.5 or listed(t)]; print("adult kept",len(keep),"of",len(pos)); random.shuffle(keep)
net=Net(); fit(net,*pack(keep,tr,1.4),epochs=4,lr=5e-3); print("sec",round(time.time()-t0))
for k,v in hold.items(): report(net,v,te,"float "+k)
net.q=True; fit(net,*pack(keep,tr,1.4),epochs=1,lr=6e-4)
torch.save(net.state_dict(),"final.pt")
# ---- integers
sd={k:v.detach().numpy() for k,v in net.state_dict().items()}; out=[]; 
def qw(w): sc=np.abs(w).max()/127; return np.clip(np.round(w/sc),-127,127).astype(np.int8),sc
E,se=qw(sd["e.weight"]); sin=se; LAY=[]
for i in range(3):
    W,sw=qw(sd[f"c.{i}.weight"]); W=W.transpose(0,2,1)   # filter,time,channel
    b=np.round(sd[f"c.{i}.bias"]/(sw*sin)).astype(np.int32); so=float(sd["a"][i])/127; r=sw*sin/so; sh=0
    while r*(1<<sh)<(1<<22): sh+=1
    LAY.append((W,b,int(round(r*(1<<sh))),sh)); sin=so
O,sw=qw(sd["o.weight"]); ob=int(round(float(sd["o.bias"][0])/(sw*sin))); unit=sw*sin
def iscore(ts):
    r=[]
    for k in range(0,len(ts),1024):
        h=E[encs(ts[k:k+1024])].astype(np.int32)
        for i,(W,b,m,sh) in enumerate(LAY):
            p=np.pad(h,((0,0),(1,1),(0,0))); w=np.concatenate([p[:,:-2],p[:,1:-1],p[:,2:]],2)
            acc=np.einsum("ntc,fc->ntf",w.astype(np.float32),W.reshape(64,-1).astype(np.float32)).round().astype(np.int64)+b
            h=np.clip((acc*m+(1<<(sh-1)))>>sh,0,127).astype(np.int32)
            h=np.maximum(h[:,0::2],h[:,1::2]) if i<2 else h.max(1)
        r.append(h@O[0].astype(np.int32)+ob)
    return np.concatenate(r)
class I:  # same report for the integer net
    pass
_s=score
import train
train.score=lambda n,ts:iscore(ts)*unit
for k,v in hold.items(): train.report(None,v,te,"8-bit "+k)
al=np.concatenate([iscore(v) for v in te.values()]); th={f:int(np.quantile(al,1-f)) for f in(.01,.003,.001)}
blob=E.tobytes()+b"".join(W.tobytes() for W,*_ in LAY)+O.tobytes()+b"".join(b.astype("<i4").tobytes() for _,b,_,_ in LAY)+struct.pack("<7i",*[x for _,_,m,sh in LAY for x in(m,sh)],ob)
open("guard_net.bin","wb").write(blob)
tv=["Minecraft NeoForge 1.21.1 - Singleplayer","Cà phê sữa đá ở Hà Nội","ロストワンの号哭 - Neru","main.rs - Editor","PPPP (feat. Hatsune Miku) - TAK","","a"*100,"Training AI Waitroom"]
u=iscore(everyday.UNSEEN); print("unseen harmless hidden:",{f:int((u>x).sum()) for f,x in th.items()},"of",len(u),[t for t,v in zip(everyday.UNSEEN,u) if v>th[.003]])
import voca; vf=list(voca.forms()); vs=iscore([x for _,x in vf]).reshape(-1,4); print("vocaloid songs",len(voca.R),"hidden per form",{k:(vs>x).sum(0).tolist() for k,x in th.items()},"still:",[voca.R[i][0] for i in np.where((vs>th[.003]).any(1))[0]][:40])
json.dump(dict(vec=[[t,int(v)] for t,v in zip(tv,iscore(tv))],thr=th,unit=unit),open("vec.json","w",encoding="utf-8"),ensure_ascii=False)
print("bytes",len(blob),"thresholds",th,"unit",unit,"vec",[int(v) for v in iscore(tv)],"sec",round(time.time()-t0))
