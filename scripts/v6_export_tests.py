#!/usr/bin/env python3
"""V6 测试汇总导出：运行标准检查并写出 artifacts/v6/test_summary.json。

用法: python3 -I scripts/v6_export_tests.py artifacts/v6/test_summary.json
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
import time
from pathlib import Path

TEST_LINE = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)$")


def run(command: list[str]) -> dict:
    started = time.monotonic()
    proc = subprocess.run(command, capture_output=True, text=True)
    elapsed = round(time.monotonic() - started, 3)
    return {
        "command": " ".join(command),
        "exit_code": proc.returncode,
        "duration_s": elapsed,
        "stdout_tail": "\n".join(proc.stdout.splitlines()[-5:]),
        "stderr_tail": "\n".join(proc.stderr.splitlines()[-5:]),
        "stdout": proc.stdout,
    }


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: v6_export_tests.py <out.json>", file=sys.stderr)
        return 2
    out = Path(sys.argv[1])
    out.parent.mkdir(parents=True, exist_ok=True)
    checks = {}
    for name, command in (
        ("fmt_check", ["cargo", "fmt", "--check"]),
        ("check_all_targets", ["cargo", "check", "--all-targets"]),
    ):
        result = run(command)
        checks[name] = {
            "command": result["command"],
            "exit_code": result["exit_code"],
            "duration_s": result["duration_s"],
            "status": "PASS" if result["exit_code"] == 0 else "FAIL",
            "stderr_tail": result["stderr_tail"],
            "stdout_tail": result["stdout_tail"],
        }
    # 基准回放测试与其它重测试并行时会因主机 CPU 抢占出现异步发现结果
    # 到达时机差异；单线程运行保证作为发布证据的结果稳定可复现。
    tests = run(["cargo", "test", "--", "--test-threads=1"])
    cases = []
    for line in tests["stdout"].splitlines():
        match = TEST_LINE.match(line.strip())
        if match:
            name, result = match.groups()
            status = {"ok": "PASS", "FAILED": "FAIL", "ignored": "NOT_RUN"}[result]
            cases.append({"case_id": name, "status": status, "reason": "" if status == "PASS" else result})
    # 只保留库测试的逐条结果；集成测试/二进制同样列入。
    lib_passed = sum(1 for c in cases if c["status"] == "PASS")
    lib_failed = sum(1 for c in cases if c["status"] == "FAIL")
    checks["cargo_test"] = {
        "command": tests["command"],
        "exit_code": tests["exit_code"],
        "duration_s": tests["duration_s"],
        "status": "PASS" if tests["exit_code"] == 0 and lib_failed == 0 else "FAIL",
        "passed": lib_passed,
        "failed": lib_failed,
        "stdout_tail": tests["stdout_tail"],
        "stderr_tail": tests["stderr_tail"],
    }

    v6_cases = [
        {
            "case_id": "G01",
            "scope": "真实搜索耗时、结算原因、区间增量、NA、session header",
            "status": "PASS" if all(c["status"] == "PASS" for c in cases if "g01_" in c["case_id"] or "v6_export" in c["case_id"]) else "FAIL",
            "tests": [c["case_id"] for c in cases if "g01_" in c["case_id"] or "v6_export" in c["case_id"]],
            "commands": [
                "cargo test --lib g01",
                "cargo test --lib v6_export",
            ],
        },
        {
            "case_id": "G03",
            "scope": "NPC worker 侧诊断聚合、不重复计数、gate/rank/reject 样本输出",
            "status": "PASS" if all(c["status"] == "PASS" for c in cases if "g03_" in c["case_id"]) else "FAIL",
            "tests": [c["case_id"] for c in cases if "g03_" in c["case_id"]],
            "commands": ["cargo test --lib g03"],
        },
        {
            "case_id": "G06",
            "scope": "静音边沿状态机、分拆 acoustic/capture 重置、reset 原因日志",
            "status": "PASS" if all(c["status"] == "PASS" for c in cases if "g06_" in c["case_id"]) else "FAIL",
            "tests": [c["case_id"] for c in cases if "g06_" in c["case_id"]],
            "commands": ["cargo test --lib g06"],
        },
    ]
    for item, prefixes, scope in (
        ("G09", ("g09_",), "颜色本地化与未知色不猜色、L21 卡片产物"),
        ("G10", ("g10_",), "热区标题简化、历史前缀单次、整卡重复/颜色去重与 L21 对比"),
    ):
        selected = [
            c
            for c in cases
            if any(prefix in c["case_id"] for prefix in prefixes)
        ]
        v6_cases.append(
            {
                "case_id": item,
                "scope": scope,
                "status": "PASS"
                if selected and all(c["status"] == "PASS" for c in selected)
                else "FAIL",
                "tests": [c["case_id"] for c in selected],
                "commands": [f"cargo test --lib {prefixes[0][:-1]}"],
            }
        )
    for item in ("G02", "G04", "G05", "G07", "G08", "G11", "G12"):
        v6_cases.append(
            {
                "case_id": item,
                "status": "NOT_RUN",
                "reason": "不在第1批范围；按 V6 计划待后续批次实现并验证",
            }
        )
    platform_cases = [
        {
            "case_id": "windows_plugin_build",
            "status": "BLOCKED",
            "reason": "当前主机为 macOS，src/plugin/mod.rs 为 #[cfg(windows)]，本机无法编译/运行 Windows DLL",
        },
        {
            "case_id": "real_audio_matrix",
            "status": "BLOCKED",
            "reason": "缺少带真值标注的同源游戏录音与真实采集环境；本批未运行 hearclear-check 真实音频矩阵",
        },
        {
            "case_id": "soak_30min",
            "status": "BLOCKED",
            "reason": "需要真实生产 worker 连续实时输入环境；本批未执行 30 分钟稳定性运行",
        },
    ]
    summary = {
        "generated_by": "scripts/v6_export_tests.py",
        "batch": "batch1 (G01/G03/G06 + G09/G10 display + baseline)",
        "checks": checks,
        "v6_cases": v6_cases,
        "platform_cases": platform_cases,
        "test_cases": cases,
    }
    out.write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {out}: passed={lib_passed} failed={lib_failed}")
    return 0 if tests["exit_code"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
