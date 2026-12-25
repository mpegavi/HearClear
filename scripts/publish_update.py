#!/usr/bin/env python3
"""把一次 HearClear 发布镜像到公开更新源，并更新其中的 version.json。

公开更新源（mpegavi/hearclear-mods）只有两样东西：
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


MAIN_REPO = "https://github.com/mpegavi/HearClear"
MAIN_RAW = "https://raw.githubusercontent.com/mpegavi/HearClear/main"


def render_public_readme(text: str) -> str:
    """把仓库 README 改成公开镜像版：图片和文档链接指向主仓库，头部保持完整。"""
    import re

    text = text.replace("[docs/settings.md](docs/settings.md)", "`docs/settings.md`")
    text = text.replace("[THIRD_PARTY.md](THIRD_PARTY.md)", "安装包内附带的 THIRD_PARTY.md")
    text = text.replace("[GPL-3.0](LICENSE)", "GPL-3.0 许可（全文见安装包内附带的 LICENSE）")
    text = text.replace("](LICENSE)", f"]({MAIN_REPO}/blob/main/LICENSE)")
    text = text.replace("](THIRD_PARTY.md)", f"]({MAIN_REPO}/blob/main/THIRD_PARTY.md)")

    def rewrite(match: "re.Match[str]") -> str:
        bang, label, target = match.group(1), match.group(2), match.group(3)
        if target.startswith(("http://", "https://", "#", "mailto:")):
            return match.group(0)
        if target.startswith("docs/images/"):
            return f"{bang}[{label}]({MAIN_RAW}/{target})"
        if target.startswith("docs/") or target in ("LICENSE", "THIRD_PARTY.md"):
            return f"{bang}[{label}]({MAIN_REPO}/blob/main/{target})"
        return match.group(0)

    text = re.sub(r"(!?)\[([^\]]*)\]\(([^)]+)\)", rewrite, text)

    # HTML 图片（例如 README 顶部带 width 的图标）不会走上面的 Markdown 规则，
    # 这里把 src="docs/images/..." 一并改写成主仓库的 raw 地址，避免镜像页裂图。
    def rewrite_img(match: "re.Match[str]") -> str:
        head, target, tail = match.group(1), match.group(2), match.group(3)
        return f"{head}{MAIN_RAW}/{target}{tail}"

    text = re.sub(
        r'(<img\b[^>]*?\bsrc=")(docs/images/[^"]+)(")',
        rewrite_img,
        text,
        flags=re.IGNORECASE,
    )
    banner = (
        "> 这里是 HearClear 的公开下载与更新页：安装包见 "
        "[Releases](https://github.com/mpegavi/hearclear-mods/releases/latest)，"
        "程序内的自动更新也从这里获取新版本。完整说明与反馈见 "
        f"[主仓库]({MAIN_REPO})。"
    )
    if banner not in text:
        marker = "\n---\n"
        index = text.find(marker)
        if index >= 0:
            text = text[: index + len(marker)] + "\n" + banner + "\n" + text[index + len(marker) :]
        else:
            text = banner + "\n\n" + text
    return text


def main() -> int:
    # Windows 控制台默认可能是 cp1252，打印中文会抛 UnicodeEncodeError。
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except (AttributeError, ValueError):
            pass
    parser = argparse.ArgumentParser()
    parser.add_argument("--tag", required=True, help="例如 v2.2.20")
    parser.add_argument("--zip", required=True)
    parser.add_argument("--notes-url", default=None)
    parser.add_argument("--notes-file", default=None, help="发布说明 Markdown；写入公开仓库的 release 正文")
    parser.add_argument("--readme", default=None, help="本地 README.md；同步到公开仓库 README.md")
    parser.add_argument("--name", default=None, help="资产名，默认 HearClear-<tag>-windows-x64.zip")
    parser.add_argument("--repo", default="mpegavi/hearclear-mods")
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
    notes = open(args.notes_file, encoding="utf-8").read().strip() + "\n" if args.notes_file else None
    readme = render_public_readme(open(args.readme, encoding="utf-8").read()) if args.readme else None

    if args.dry_run:
        print(f"[dry-run] 会发布 {args.repo} {args.tag}，并写 version.json {version}")
        if notes is not None:
            print(f"[dry-run] 会写入 release 正文（{len(notes)} 字符）")
        if readme is not None:
            print(f"[dry-run] 会同步 README.md（{len(readme)} 字符）")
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
                "body": notes or f"HearClear {args.tag} 的 Windows x64 安装包（公开镜像，供自动更新使用）。",
            },
        )
    if status not in (200, 201):
        print(f"创建 release 失败：{status} {release}")
        return 1
    release_id = release["id"]
    if notes is not None and release.get("body") != notes:
        status, updated = call(
            "PATCH",
            f"{API}/repos/{args.repo}/releases/{release_id}",
            token,
            {"body": notes},
        )
        if status != 200:
            print(f"更新 release 正文失败：{status} {updated}")
            return 1
        print(f"release {args.tag} 正文已更新")
    if readme is not None:
        message = f"Sync README with {args.tag}"
        status, current = call("GET", f"{API}/repos/{args.repo}/contents/README.md", token)
        payload = {
            "message": message,
            "content": base64.b64encode(readme.encode()).decode(),
        }
        if status == 200:
            if base64.b64decode(current["content"]).decode() == readme:
                print("README.md 已是最新")
                readme = None
            else:
                payload["sha"] = current["sha"]
        if readme is not None:
            status, result = call("PUT", f"{API}/repos/{args.repo}/contents/README.md", token, payload)
            if status not in (200, 201):
                print(f"更新 README.md 失败：{status} {result}")
                return 1
            print(f"README.md 已同步到 {args.tag}")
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
        "notes": args.notes_url or f"https://github.com/mpegavi/hearclear-mods/releases/tag/{args.tag}",
        "zip": f"https://github.com/{args.repo}/releases/download/{args.tag}/{name}",
        "size": len(data),
        "sha256": digest,
    }
    manifest_bytes = (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode()
    # 每个 release 另附一份该版本的 version.json 资产：releases.atom 不缓存，程序
    # 发现新 tag 后可直接按 tag 取这份清单，不必等 main 上 raw 文件的 CDN 缓存过期。
    if "version.json" not in names:
        status, asset = call(
            "POST",
            f"{UPLOADS}/repos/{args.repo}/releases/{release_id}/assets?name=version.json",
            token,
            raw=manifest_bytes,
            content_type="application/json",
        )
        if status not in (200, 201):
            print(f"上传版本清单失败：{status} {asset}")
            return 1
        print("已上传该版本的 version.json 资产")
    status, current = call("GET", f"{API}/repos/{args.repo}/contents/version.json", token)
    payload = {
        "message": f"Update version.json to {version}",
        "content": base64.b64encode(manifest_bytes).decode(),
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
