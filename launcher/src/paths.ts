// 按点分路径读写配置对象（与 hearclear.json 的字段层级一一对应）。

export function getPath(obj: unknown, path: string): unknown {
  let cur: unknown = obj
  for (const part of path.split('.')) {
    if (cur == null || typeof cur !== 'object') return undefined
    cur = (cur as Record<string, unknown>)[part]
  }
  return cur
}

/// 写入一个值。`null` 表示「不填」（Rust 侧的 `Option::None`，序列化成 null）。
export function setPath(obj: unknown, path: string, value: unknown): void {
  const parts = path.split('.')
  let cur = obj as Record<string, unknown>
  for (let i = 0; i < parts.length - 1; i++) {
    const part = parts[i]
    const next = cur[part]
    if (next == null || typeof next !== 'object') cur[part] = {}
    cur = cur[part] as Record<string, unknown>
  }
  cur[parts[parts.length - 1]] = value
}

/// 删除一个键（恢复默认时，原本没有的字段要删掉而不是写成 null）。
export function deletePath(obj: unknown, path: string): void {
  const parts = path.split('.')
  let cur = obj as Record<string, unknown>
  for (let i = 0; i < parts.length - 1; i++) {
    const next = cur[parts[i]]
    if (next == null || typeof next !== 'object') return
    cur = next as Record<string, unknown>
  }
  delete cur[parts[parts.length - 1]]
}

export function sameJson(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b)
}
