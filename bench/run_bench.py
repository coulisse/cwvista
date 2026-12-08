#!/usr/bin/env python3
"""Benchmark of Ollama models for the cwvista correction step.
Same request as src/correction.rs (system prompt, options, post-checks).
Usage: run_bench.py [--nr] model [model ...]
--nr applies the noise removal the app does while NR is on."""
import json, re, sys, time, urllib.request, pathlib, statistics

ROOT = pathlib.Path(__file__).resolve().parent
PROMPT = (ROOT.parent / "ollama-prompt.md").read_text()
URL = "http://127.0.0.1:11434/api/generate"

def lev(a, b):
    p = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        c = [i]
        for j, y in enumerate(b, 1):
            c.append(min(p[j] + 1, c[j - 1] + 1, p[j - 1] + (x != y)))
        p = c
    return p[-1]

WORDS = set("ES IS HI HE IT TEST THE THIS HIS SEE SHE SET SIT SITE TIE".split())

def remove_noise(text):
    """Same as remove_noise in src/correction.rs."""
    tokens = text.split()
    static = lambda t: set(t) <= set("EISHT") and t not in WORDS
    if sum(map(static, tokens)) * 2 > len(tokens):
        return text
    kept, i = [], 0
    while i < len(tokens):
        j = i
        while j < len(tokens) and static(tokens[j]):
            j += 1
        if j == i:
            kept.append(tokens[i])
            i += 1
            continue
        letters = "".join(tokens[i:j])
        farewell = letters == "EE" and kept[-1:] in (["TU"], ["73"])
        if len(letters) < 2 or farewell:
            kept += tokens[i:j]
        i = j
    return " ".join(kept)

def ask(model, text):
    body = {"model": model, "system": PROMPT, "prompt": text, "stream": False,
            "keep_alive": "10m",
            "options": {"temperature": 0, "top_p": 0.1, "repeat_penalty": 1.2,
                        "num_ctx": 2048, "num_predict": 64}}
    if model.split("/")[-1].split(":")[0] == "qwen3" or "spark" in model.lower():
        body["think"] = False
    req = urllib.request.Request(URL, json.dumps(body).encode(),
                                 {"Content-Type": "application/json"})
    t = time.time()
    with urllib.request.urlopen(req, timeout=300) as r:
        v = json.load(r)
    return v, time.time() - t

def valid(out, inp, v):
    """Post-checks done by the app: failure = original text is kept."""
    if v.get("done") is not True or v.get("done_reason") not in (None, "stop"):
        return False
    if not out or any(ord(c) < 32 or ord(c) > 255 for c in out):
        return False
    return len(out) <= max(len(inp) * 2, 32)

NR = False

CALL = re.compile(r"\b(?=[A-Z0-9]*[A-Z])(?=[A-Z0-9]*\d)[A-Z0-9]{1,2}\d[A-Z]{1,3}\b")

def run(model, cases):
    rows = []
    for cat, inp, exp in cases:
        v, dt = ask(model, remove_noise(inp) if NR else inp)
        raw = (v.get("response") or "").strip().upper()
        raw = raw.splitlines()[0].strip() if raw else ""
        ok = valid(raw, inp, v)
        out = raw if ok else inp          # app falls back to the original
        d = lev(out, exp)
        invented = [c for c in CALL.findall(out) if c not in CALL.findall(inp + " " + exp)]
        rows.append(dict(cat=cat, inp=inp, exp=exp, out=out, raw=raw, valid=ok,
                         exact=out == exp, dist=d, sim=1 - d / max(len(exp), len(out), 1),
                         base_dist=lev(inp, exp), invented=invented, dt=dt))
    return rows

if __name__ == "__main__":
    args = sys.argv[1:]
    NR = "--nr" in args
    models = [a for a in args if a != "--nr"]
    cases = [l.rstrip("\n").split("\t") for l in open(ROOT / "cases.tsv") if l.strip()]
    result = {}
    for m in models:
        print(f"== {m}", file=sys.stderr, flush=True)
        ask(m, "CQ CQ DE W1AW K")  # warm-up / load
        result[m] = run(m, cases)
    json.dump(result, open(ROOT / "results.json", "w"), indent=1)
    cats = sorted({c[0] for c in cases})
    print(f"{'model':34}{'exact':>8}{'sim%':>7}{'better':>8}{'worse':>7}{'invalid':>8}{'invent':>7}{'med s':>7}{'p90 s':>7}")
    for m, rows in result.items():
        n = len(rows)
        better = sum(r["dist"] < r["base_dist"] for r in rows)
        worse = sum(r["dist"] > r["base_dist"] for r in rows)
        dts = sorted(r["dt"] for r in rows)
        print(f"{m:34}{sum(r['exact'] for r in rows):>5}/{n:<2}{100*statistics.mean(r['sim'] for r in rows):7.1f}"
              f"{better:8}{worse:7}{sum(not r['valid'] for r in rows):8}{sum(bool(r['invented']) for r in rows):7}"
              f"{statistics.median(dts):7.2f}{dts[int(.9*(n-1))]:7.2f}")
    print("\nexact match per category")
    print(f"{'category':10}" + "".join(f"{m.split('/')[-1][:14]:>16}" for m in result))
    for c in cats:
        print(f"{c:10}" + "".join(
            f"{sum(r['exact'] for r in rows if r['cat']==c):>8}/{sum(r['cat']==c for r in rows):<7}" for rows in result.values()))
