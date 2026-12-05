import re, glob, json, statistics
from run_bench import lev
TRUTH = "BK VR2GM VR2GM DE BH4FCD BH4FCD GE OM XU UR RST 559 55N OP YAN YAN BK CFM VR2GM DE BH4FCD OK TNX QSO HPE CUAGN SN 73 TU E E"
def clean(p):
    t = open(p, errors="replace").read()
    t = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", t)
    t = "\n".join(l for l in t.splitlines() if not l.startswith(("Level:", "AI:")))
    return re.sub(r"\s+", " ", t).strip().upper()
def stats(log):
    try: t = open(log, errors="replace").read()
    except: return 0
    return t.count("--- Input ---")
KEYS = ["BH4FCD", "VR2GM", "599", "TNX", "QSO", "73", "CUAGN"]
tags = ["base", "qwen25_7b", "spark4b_q4", "spark17b_q4", "spark4b_bf16", "spark17b_bf16", "qwen3_8b"]
print(f"{'':14}{'001 dist':>9}{'001 sim%':>9}{'keys 001':>9}{'keys 002':>9}{'keys 003':>9}{'len001':>7}{'len002':>7}{'len003':>7}{'calls':>7}")
out = {}
for tag in tags:
    r = {n: clean(f"real/{tag}_{n}.raw") for n in (1, 2, 3)}
    out[tag] = r
    d = lev(r[1], TRUTH); sim = 100 * (1 - d / max(len(r[1]), len(TRUTH)))
    k = {n: sum(r[n].count(x) > 0 for x in KEYS) for n in r}
    calls = sum(stats(f"real/{tag}_{n}.log") for n in (1, 2, 3))
    print(f"{tag:14}{d:9}{sim:9.1f}{k[1]:>7}/7{k[2]:>7}/7{k[3]:>7}/7{len(r[1]):7}{len(r[2]):7}{len(r[3]):7}{calls:7}")
json.dump(out, open("real/results_real.json", "w"), indent=1)
