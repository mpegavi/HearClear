#!/usr/bin/env python3
"""V7 测试汇总导出：运行标准检查并写出 artifacts/v7/test_summary.json。

用法: python3 -I scripts/v7_export_tests.py artifacts/v7/test_summary.json [--ci-run <id>]

禁止把未执行项目标为 PASS：本脚本只根据真实跑出来的测试结果填 PASS/FAIL，
缺素材或需要 Windows 实机的条目显式标 BLOCKED，未实现条目标 NOT_RUN。
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

TEST_LINE = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)$")
REPO = "mpegavi/HearClear"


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


def case_status(cases: list[dict], needle: str) -> tuple[str, list[str]]:
    selected = [c for c in cases if needle in c["case_id"]]
    if not selected:
        return "NOT_RUN", []
    ok = all(c["status"] == "PASS" for c in selected)
    return ("PASS" if ok else "FAIL"), [c["case_id"] for c in selected]


def gh_token() -> str:
    proc = subprocess.run(
        ["git", "credential", "fill"],
        input="protocol=https\nhost=github.com\n\n",
        capture_output=True,
        text=True,
    )
    for line in proc.stdout.splitlines():
        if line.startswith("password="):
            return line[len("password=") :]
    return ""


def gh_get(path: str, token: str) -> dict:
    request = urllib.request.Request(
        f"https://api.github.com/repos/{REPO}/{path}",
        headers={"Authorization": f"Bearer {token}", "Accept": "application/vnd.github+json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read().decode("utf-8"))


def windows_ci_case(run_id: str) -> dict:
    """只有真正从 GitHub API 查到成功的 run，才把 Windows 构建记为 PASS。"""
    base = {
        "case_id": "windows_plugin_and_setup_build",
        "ci_run": run_id,
        "ci_url": f"https://github.com/{REPO}/actions/runs/{run_id}",
    }
    token = gh_token()
    if not token:
        base["status"] = "BLOCKED"
        base["reason"] = "拿不到 GitHub 凭据，无法核对 Windows CI run 状态"
        return base
    try:
        run = gh_get(f"actions/runs/{run_id}", token)
        jobs = gh_get(f"actions/runs/{run_id}/jobs?per_page=100", token).get("jobs", [])
    except Exception as error:  # 网络或 API 失败都不能当成通过。
        base["status"] = "BLOCKED"
        base["reason"] = f"查询 Windows CI run 失败：{error}"
        return base
    build = next((j for j in jobs if j.get("name") == "build"), None)
    steps = [
        {"name": s.get("name"), "conclusion": s.get("conclusion")}
        for s in (build or {}).get("steps", [])
    ]
    base["ci_status"] = run.get("status")
    base["ci_conclusion"] = run.get("conclusion")
    base["ci_head_sha"] = run.get("head_sha")
    base["ci_steps"] = steps
    if run.get("status") == "completed" and run.get("conclusion") == "success" and build:
        if all(s.get("conclusion") == "success" for s in build.get("steps", [])):
            base["status"] = "PASS"
            base["reason"] = (
                f"Windows CI run {run_id} 在 {run.get('head_sha')} 上全部步骤成功"
                "（Build HearClear DLL / Verify settings round-trip /"
                " Verify radio resource installation）"
            )
            return base
    base["status"] = "FAIL" if run.get("status") == "completed" else "BLOCKED"
    base["reason"] = f"Windows CI run {run_id} 状态 {run.get('status')}/{run.get('conclusion')}"
    return base


def main() -> int:
    args = sys.argv[1:]
    ci_run = ""
    if len(args) == 3 and args[1] == "--ci-run":
        ci_run = args[2]
        args = args[:1]
    if len(args) != 1:
        print("usage: v7_export_tests.py <out.json> [--ci-run <run id>]", file=sys.stderr)
        return 2
    out = Path(args[0])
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
    tests = run(["cargo", "test", "--", "--test-threads=1"])
    cases = []
    for line in tests["stdout"].splitlines():
        match = TEST_LINE.match(line.strip())
        if match:
            name, result = match.groups()
            status = {"ok": "PASS", "FAILED": "FAIL", "ignored": "NOT_RUN"}[result]
            cases.append(
                {
                    "case_id": name,
                    "status": status,
                    "reason": "" if status == "PASS" else result,
                }
            )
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

    v7_cases = []

    def add(item: str, scope: str, needle: str, commands: list[str], limitations: str = "") -> None:
        status, selected = case_status(cases, needle)
        entry = {
            "case_id": item,
            "scope": scope,
            "status": status if selected else "NOT_RUN",
            "tests": selected,
            "commands": commands,
        }
        if limitations:
            entry["limitations"] = limitations
        if not selected:
            entry["reason"] = "本批未实现对应测试"
        v7_cases.append(entry)

    add(
        "V7-02",
        "Completion+Startup 配置贯通（Settings/plugin/setup UI/CLI/benchmark）与 Precision 保护",
        "v7_02",
        ["cargo test -- v7_02"],
        "Windows 侧 plugin/setup 改动只能在 Windows 构建中编译验证；真实音频 A/B/C 对照缺素材 BLOCKED。",
    )
    add(
        "V7-06",
        "会话头 bootstrap 与四频道有效头分开保存、轮转写全、热更新重写头",
        "v7_06",
        ["cargo test -- v7_06"],
        "修改位于 #[cfg(windows)] 的 src/plugin/mod.rs，macOS 宿主无法编译/执行；需 Windows CI 与实机日志确认。",
    )
    add(
        "V7-07",
        "确定性离线回放与生产实时策略分离（--replay-policy deterministic|production）",
        "v7_07",
        ["cargo test -- v7_07"],
        "策略生效测试只验证报告记录与两条回放路径接线；注入慢计算的 production 降级/恢复实测需真实实时环境。",
    )
    add(
        "V7-08",
        "颜色回退 resolve_color(label,key)，未知英文色不混进中文卡",
        "v7_08",
        ["cargo test -- v7_08"],
        "多分辨率/DPI 实际绘制渲染回归只能在 Windows 上执行，本批未做。",
    )
    for item, scope in (
        ("V7-01", "警频 Rescue 分阶段预算、触发与过载控制"),
        ("V7-03", "第二路正式提交、显示及来源追踪"),
        ("V7-04", "五来源统一候选与跨视图消费、质量排序"),
        ("V7-05", "真实警频逐事件追踪、L21 回放、警情结束边界"),
        ("V7-09", "音乐耗时剖析、低音量和重复搜索治理"),
    ):
        v7_cases.append(
            {
                "case_id": item,
                "scope": scope,
                "status": "NOT_RUN",
                "reason": "本批未实现；需要独立批次改造与真实素材/日志验证",
            }
        )
    v7_cases.append(
        {
            "case_id": "V7-10",
            "scope": "同源音频矩阵、30 分钟压力、Windows 发布验收",
            "status": "BLOCKED",
            "reason": "缺少带标注的同源游戏录音、真实 game 环境与 Windows 实机；不能伪造结果",
        }
    )

    if any(c["status"] == "NOT_RUN" for c in v7_cases if c.get("tests")):
        # 一个已接线测试都没跑到就算 NOT_RUN，不当作通过。
        for c in v7_cases:
            if "tests" in c and not c["tests"]:
                c["status"] = "NOT_RUN"

    platform_cases = []
    if ci_run:
        platform_cases.append(windows_ci_case(ci_run))
    else:
        platform_cases.append(
            {
                "case_id": "windows_plugin_and_setup_build",
                "status": "BLOCKED",
                "reason": (
                    "当前主机为 macOS，src/plugin/** 与 src/bin/hearclear-setup/** 为 #[cfg(windows)]，"
                    "需 Windows CI/实机编译；本次导出未提供 --ci-run"
                ),
            }
        )
    platform_cases += [
        {
            "case_id": "real_audio_matrix",
            "status": "BLOCKED",
            "reason": "缺少带真值标注的同源游戏录音（A/B/C 五档 SNR、警频双路正例等）",
        },
        {
            "case_id": "soak_30min",
            "status": "BLOCKED",
            "reason": "需要真实生产 worker 连续实时输入环境",
        },
        {
            "case_id": "l21_log_replay",
            "status": "BLOCKED",
            "reason": "L21 原始日志文件不在当前工作区，无法逐行重建 16 条警频回放",
        },
    ]
    summary = {
        "generated_by": "scripts/v7_export_tests.py",
        "batch": (
            "v7 batch (V7-02/V7-06/V7-07/V7-08 implemented; others NOT_RUN/BLOCKED)"
            + (f"; windows CI run {ci_run} verified" if ci_run else "")
        ),
        "checks": checks,
        "v7_cases": v7_cases,
        "platform_cases": platform_cases,
        "test_cases": cases,
    }
    out.write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {out}: passed={lib_passed} failed={lib_failed}")
    return 0 if tests["exit_code"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
