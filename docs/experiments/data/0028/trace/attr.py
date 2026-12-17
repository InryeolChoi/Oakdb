import re, sys, collections
lines=open(sys.argv[1]).read().split("\n")
start=next(i for i,l in enumerate(lines) if l.startswith("Call graph:"))
end=next(i for i,l in enumerate(lines) if l.startswith("Total number in stack"))
stack=[]; out=collections.Counter(); total_worker=0
pat=re.compile(r"^(\s*[+!:| ]*)(\d+)\s+(.*)$")
def short(name):
    m=re.search(r"_R\w+", name)
    return name.split(" (in")[0]
for l in lines[start+1:end]:
    m=pat.match(l)
    if not m: continue
    depth=len(m.group(1)); cnt=int(m.group(2)); name=m.group(3)
    while stack and stack[-1][0]>=depth: stack.pop()
    stack.append((depth,cnt,name))
    if "__psynch_mutexwait" in name and any("oakdb worker" in s[2] for s in stack):
        # find the closest ancestor that names what is locked
        tag="other"
        for d,c,n in reversed(stack):
            if "watch" in n and "changed" in n: tag="watch::changed (closing)"; break
            if "drop_notified" in n or "Notified" in n and "drop" in n: tag="Notify drop (closing)"; break
            if "notify" in n.lower() and "tokio" in n: tag="tokio Notify"; break
            if "inject" in n.lower() or "Inject" in n: tag="tokio inject queue"; break
            if "steal" in n.lower(): tag="tokio steal"; break
            if "worker" in n and "Context" in n and ("run" in n or "park" in n): tag="tokio worker loop (shared queue / park)"; break
            if "scheduler" in n and "multi_thread" in n: tag="tokio scheduler: "+re.sub(r".*multi_thread","",n)[:80]; break
            if "timer" in n.lower() or "time" in n and "tokio" in n and "driver" in n: tag="tokio timer"; break
            if "oakdb" in n and "tokio" not in n: tag="oakdb: "+n[:100]; break
        out[tag]+=cnt
    if re.search(r"Thread_\d+: oakdb worker", name): total_worker+=cnt
print("worker samples", total_worker)
for k,v in out.most_common(15): print(v, f"{v/total_worker*100:.1f}%", k)
