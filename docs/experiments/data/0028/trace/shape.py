import csv, sys
sys.path.insert(0, "docs/experiments/scripts")
import bench_network as bn
path, load, clients = sys.argv[1], "w1", int(sys.argv[2])
rows=[r for r in csv.DictReader(open(path)) if r["kind"]=="ab" and int(r["clients"])==clients and not r["failed"]]
sides=list(dict.fromkeys(r["server"] for r in rows))
edges=[0,2,4,6,8,9,10,11,12,14,16,20,24,32,48,1000]
print("| ms | "+" | ".join(sides)+" |"); print("|---"*(len(sides)+1)+"|")
dist={}
for s in sides:
    c={}
    for r in rows:
        if r["server"]!=s: continue
        for part in filter(None, r["hist"].split(";",1)[1].split(",")):
            b,n=map(int,part.split(":")); mid=(bn.bucket_low(b)+bn.bucket_low(b+1))/2/1000
            for i in range(len(edges)-1):
                if edges[i]<=mid<edges[i+1]: c[i]=c.get(i,0)+n
    tot=sum(c.values()); dist[s]={i:c.get(i,0)/tot for i in range(len(edges)-1)}
for i in range(len(edges)-1):
    print(f"| {edges[i]}–{edges[i+1]} | "+" | ".join(f"{dist[s][i]*100:.1f}%" for s in sides)+" |")
