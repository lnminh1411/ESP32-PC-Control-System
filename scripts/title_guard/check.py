import re,sys,numpy as np
sys.path.insert(0,"."); from train import encs,listed
B=open("guard_net.bin","rb").read(); E=np.frombuffer(B,np.int8,512*32).reshape(512,32); at=512*32; W=[]
for c in(32,64,64): W.append(np.frombuffer(B,np.int8,64*3*c,at).reshape(64,-1)); at+=64*3*c
O=np.frombuffer(B,np.int8,64,at); at+=64; b=np.frombuffer(B,"<i4",192,at).reshape(3,64); sc=np.frombuffer(B,"<i4",7,at+768)
def score(ts):
    h=E[encs(ts)].astype(np.int64)
    for i in range(3):
        p=np.pad(h,((0,0),(1,1),(0,0))); w=np.concatenate([p[:,:-2],p[:,1:-1],p[:,2:]],2); a=w@W[i].T.astype(np.int64)+b[i]
        h=np.clip((a*int(sc[2*i])+(1<<(int(sc[2*i+1])-1)))>>int(sc[2*i+1]),0,127); h=np.maximum(h[:,0::2],h[:,1::2]) if i<2 else h.max(1)
    return h@O.astype(np.int64)+int(sc[6])
if __name__=="__main__":
    T=set()
    for l in open("real.txt",encoding="utf-8"):
        l=l.strip()
        m=re.match(r"(.+) \| \d+x \|",l)
        if m: T.add(m.group(1))
        elif re.match(r"\d\d:00 ",l): T|={re.sub(r" \(\d+ min\)$","",x) for x in l[6:].split("; ")}
        elif re.match(r"[\w.-]+\.exe: ",l): T.add(l.split(": ",1)[1])
    T=sorted(t for t in T if len(t)>=8); s=score(T); print(len(T),"real titles; hidden:",int((s>19901).sum()))
    for i in np.argsort(-s)[:8]: print(int(s[i]),T[i][:90])
