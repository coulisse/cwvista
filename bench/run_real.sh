#!/bin/bash
# usage: run_real.sh MODEL TAG   -> real/<tag>_<n>.txt (+ .log with the model exchanges)
S=/tmp/claude-1000/s/303829312392/scratchpad/real
B=/home/corrado/programming/cwvista
O=$B/bench/real; mkdir -p $O
model=$1; tag=$2
for n in ${3:-1 2 3}; do
  cat > $S/$tag.toml <<EOF
mycallsign = "IZ1ABC"
stdin = true
rate = 8000
frequency = 650
ollama = true
ollama-model = "$model"
ollama-prompt = "$B/ollama-prompt.md"
ollama-debug = "$O/${tag}_$n.log"
EOF
  rm -f $O/${tag}_$n.log
  python3 $B/bench/pace.py $S/q$n.raw | /tmp/claude-1000/s/303829312392/scratchpad/cwcopy/target/release/cwvista --config $S/$tag.toml > $O/${tag}_$n.raw 2>$O/${tag}_$n.err
  echo "done $tag $n"
done
