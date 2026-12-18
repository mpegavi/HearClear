#!/usr/bin/env python3
"""把一次 HearClear 发布镜像到公开更新源，并更新其中的 version.json。

公开更新源（mpegavi/hearclear-updates）只有两样东西：
  * 每个版本一个 release，里面是 HearClear-vX-windows-x64.zip（匿名可下）
  * main 分支上的 version.json，程序用它判断有没有新版本

需要 UPDATE_TOKEN（能写公开仓库的 PAT）。没有 token 时不报错，只打一行提示，
这样 fork 或本地构建照样能跑完发布流程。
"""

import argparse
import base64
import hashlib
import json
import os
import sys
import urllib.error
import urllib.request

API = "https://api.github.com"
UPLOADS = "https://uploads.github.com"


def call(method, url, token, payload=None, raw=None, content_type="application/json"):
    data = raw if raw is not None else (json.dumps(payload).encode() if payload is not None else None)
    request = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "Content-Type": content_type,
            "User-Agent": "HearClear-publish",
        },
    )
    try:
        with urllib.request.urlopen(request) as response:
            body = response.read()
            return response.status, (json.loads(body) if body else {})
    except urllib.error.HTTPError as error:
        return error.code, {"error": error.read().decode(errors="replace")}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--tag", required=True, help="例如 v2.2.20")
    parser.add_argument("--zip", required=True)
    parser.add_argument("--notes-url", default=None)
    parser.add_argument("--name", default=None, help="资产名，默认 HearClear-<tag>-windows-x64.zip")
    parser.add_argument("--repo", default="mpegavi/hearclear-updates")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    token = os.environ.get("UPDATE_TOKEN") or ""
    if not token:
        print("UPDATE_TOKEN 没配置，跳过镜像到公开更新源。")
        return 0

    version = args.tag.lstrip("v")
    data = open(args.zip, "rb").read()
    digest = hashlib.sha256(data).hexdigest()
    print(f"{args.zip}: {len(data)} 字节 sha256 {digest[:16]}…")

    if args.dry_run:
        print(f"[dry-run] 会发布 {args.repo} {args.tag}，并写 version.json {version}")
        return 0

    status, release = call("GET", f"{API}/repos/{args.repo}/releases/tags/{args.tag}", token)
    if status == 404:
        status, release = call(
            "POST",
            f"{API}/repos/{args.repo}/releases",
            token,
            {
                "tag_name": args.tag,
                "name": f"HearClear {args.tag} 安装包",
                "body": f"HearClear {args.tag} 的 Windows x64 安装包（公开镜像，供自动更新使用）。",
            },
        )
    if status not in (200, 201):
        print(f"创建 release 失败：{status} {release}")
        return 1
    release_id = release["id"]
    names = {asset["name"] for asset in release.get("assets", [])}
    name = args.name or f"HearClear-{args.tag}-windows-x64.zip"
    if name not in names:
        status, asset = call(
            "POST",
            f"{UPLOADS}/repos/{args.repo}/releases/{release_id}/assets?name={name}",
            token,
            raw=data,
            content_type="application/zip",
        )
        if status not in (200, 201):
            print(f"上传安装包失败：{status} {asset}")
            return 1
        print(f"已上传 {asset['name']}")

    manifest = {
        "version": version,
        "published": (release.get("published_at") or "")[:10],
        "notes": args.notes_url or f"https://github.com/mpegavi/hearclear-updates/releases/tag/{args.tag}",
        "zip": f"https://github.com/{args.repo}/releases/download/{args.tag}/{name}",
        "size": len(data),
        "sha256": digest,
    }
    status, current = call("GET", f"{API}/repos/{args.repo}/contents/version.json", token)
    payload = {
        "message": f"Update version.json to {version}",
        "content": base64.b64encode(
            (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode()
        ).decode(),
    }
    if status == 200:
        payload["sha"] = current["sha"]
    status, result = call("PUT", f"{API}/repos/{args.repo}/contents/version.json", token, payload)
    if status not in (200, 201):
        print(f"写 version.json 失败：{status} {result}")
        return 1
    print(f"version.json 已更新到 {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
