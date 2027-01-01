"""Builds the title lists. Nothing is printed but counts."""
import glob,os,random,re,unicodedata,numpy as np,pandas as pd
D=os.environ["TITLE_DATA"]+"/"; C=os.environ["TITLE_TEXTS"]+"/"; ROOTS=os.environ["TITLE_ROOTS"].split(";"); random.seed(1)
norm=lambda s:re.sub(r"\s+"," ",str(s)).strip()
def uniq(x,n=None):
    x=list(dict.fromkeys(t for t in map(norm,x) if 3<=len(t)<=200)); random.shuffle(x); return x[:n]
xv=uniq(pd.read_csv(D+"xv.csv",usecols=["name"]).name.dropna())
ph=uniq(pd.read_csv(D+"ph.csv",sep="‽",engine="python",usecols=["video_title"],on_bad_lines="skip",encoding="utf-8").video_title.dropna())
s=pd.read_csv(D+"spotify.csv").dropna(subset=["track_name","artists"]).drop_duplicates("track_name")
neg={"song":uniq(s.track_name+" - "+s.artists.str.split(";").str[0]),"songname":uniq(s.track_name,30000)}
t=pd.read_parquet(D+"trending.parquet"); y=pd.read_parquet(D+"yt.parquet")
neg["youtube"]=uniq(list(t.title)+list(y.text))
neg["desc"]=uniq([p for d in t.description.dropna() for p in re.split(r"[\n.!?]",d)[:6] if "http" not in p],40000)
def wiki(l,n):
    d=pd.read_parquet(C+f"ner-real/wikiann_{l}.parquet"); col="tokens"; out=[]
    for w in d[col]:
        out.append(("" if l in("ja","zh") else " ").join(w).replace("",""))
    return uniq([o[:120] for o in out],n)
for l,n in dict(en=20000,vi=20000,ja=10000,de=5000,fr=5000,es=5000,ko=4000,ru=4000,zh=5000).items():
    try: neg["wiki_"+l]=wiki(l,n)
    except Exception as e: print("wiki",l,repr(e)[:80])
for l,n in dict(vie=15000,jpn=25000,cmn=6000,kor=4000,rus=4000).items():
    neg["say_"+l]=uniq([r.rstrip("\n").split("\t")[2] for r in open(C+f"tatoeba/{l}_sentences.tsv",encoding="utf-8") if r.count("\t")>=2],n)
files=[]
for root in ROOTS:
    for d,ds,fs in os.walk(root):
        ds[:]=[x for x in ds if x not in(".git","node_modules","target","bin","obj","build")]
        files+=[f for f in fs]+[os.path.basename(d)]
heads=[l.strip("# \n`*") for f in [g for r in ROOTS for g in glob.glob(r+"/**/*.md",recursive=True) if "node_modules" not in g] for l in open(f,encoding="utf-8",errors="ignore") if l.startswith(("#","- "))]
apps=["Visual Studio Code","Notepad","File Explorer","Task Manager","Settings","Discord","Steam","Windows PowerShell","Terminal","Claude","Obsidian","Word","Excel","Paint","OBS Studio","GitHub","Gmail","Google Search","Stack Overflow","Reddit","Wikipedia"]
neg["window"]=uniq([f"{a} - {random.choice(apps)}" for a in random.sample(files,min(12000,len(files)))]+[f"{h[:90]} - {random.choice(apps)}" for h in random.sample(heads,min(8000,len(heads)))]+apps*3)
neg["app"]=uniq(files,8000)
import pickle; pickle.dump(dict(xv=xv,ph=ph,neg=neg),open(D+"data.pkl","wb"))
print("adult",len(xv),len(ph)); print({k:len(v) for k,v in neg.items()},sum(map(len,neg.values())))
