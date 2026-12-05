#!/bin/bash
cd /home/corrado/programming/cwvista/bench
./run_real.sh qwen2.5:7b qwen25_7b
./run_real.sh hf.co/XHToken/Spark-X2.5-4B-GGUF:Q4_K_M spark4b_q4
./run_real.sh hf.co/XHToken/Spark-X2.5-1.7B-GGUF:Q4_K_M spark17b_q4
./run_real.sh SparkLLM/Spark-X2.5-4B spark4b_bf16
./run_real.sh SparkLLM/Spark-X2.5-1.7B spark17b_bf16
echo ALLDONE
