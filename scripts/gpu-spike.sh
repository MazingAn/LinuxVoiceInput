#!/usr/bin/env bash
# GPU(CUDA) 路径验证脚本（第 0.5 步遗留，结论见 ADR-009 增补）
# 前置：/tmp/sherpa-gpu-libs（sherpa-onnx GPU 共享库）、
#       /tmp/cudnn-venv（pip 的 nvidia-cudnn-cu12）、CUDA 12.x、模型已下载
set -e
export LD_LIBRARY_PATH="/tmp/sherpa-gpu-libs:/tmp/cudnn-venv/lib/python3.12/site-packages/nvidia/cudnn/lib:/tmp/cudnn-venv/lib/python3.12/site-packages/nvidia/cublas/lib:/usr/local/cuda/lib64${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
WAV="${1:-$HOME/models/linux-voice-input/qwen3-asr-0.6b/test_wavs/raokouling.wav}"
exec ./target/release/lvi-spike-gpu --provider cuda --engine qwen3 "$WAV"
