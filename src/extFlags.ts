/// 可选扩展标记：进阶原始传感器 / FPS 帧率 / 程序检测。
/// 主题列表、首页下拉与在线素材列表共用同一套警告图标与文案。
export interface ExtFlags {
  advanced?: boolean;
  fps?: boolean;
  activity?: boolean;
}

export function hasExt(flags: ExtFlags | null | undefined): boolean {
  return !!(flags && (flags.advanced || flags.fps || flags.activity));
}

export function extLabel(flags: ExtFlags | null | undefined): string {
  const parts: string[] = [];
  if (flags?.advanced) parts.push("进阶数据");
  if (flags?.fps) parts.push("FPS 帧率");
  if (flags?.activity) parts.push("程序检测");
  return parts.join("、");
}

export function extTitle(flags: ExtFlags | null | undefined): string {
  const label = extLabel(flags);
  return label ? `警告标志：使用扩展功能（${label}）` : "警告标志：使用扩展功能";
}
