import re, sys, collections
lines=open(sys.argv[1]).read().split("\n")
start=next(i for i,l in enumerate(lines) if l.startswith("Call graph:"))
end=next(i for i,l in enumerate(lines) if l.startswith("Total number in stack"))
stack=[]; out=collections.Counter()
pat=re.compile(r"^(\s*[+!:| ]*)(\d+)\s+(.*)$")
def clean(n):
    n=n.split("  (in")[0]
    for k in ["closing","read_some","read_frame","changed_impl","poll_notified","drop_notified","committed","serve","connection","wait_for","Notified","snapshot","begin","execute","answer","run_one","point"]:
        pass
    return n[-90:]
for l in lines[start+1:end]:
    m=pat.match(l)
    if not m: continue
    depth=len(m.group(1)); cnt=int(m.group(2)); name=m.group(3)
    while stack and stack[-1][0]>=depth: stack.pop()
    stack.append((depth,cnt,name))
    if "__psynch_mutexwait" in name and any("oakdb worker" in s[2] for s in stack):
        chain=[clean(n) for d,c,n in stack if ("oakdb" in n or "tokio" in n) and "mutex" not in n.lower()][-4:]
        out[" <- ".join(reversed(chain))]+=cnt
for k,v in out.most_common(8): print(v, k, "\n")
