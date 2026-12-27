/**
 * 全局主题化悬停提示：接管原生 `title` 属性（避免 WebView2 弹出刺眼的白底黑框系统提示）。
 *
 * 原理：
 * - `pointerover` 时把元素上的 `title` 暂存到 `data-tip` 并移除 `title`，阻止原生提示；
 * - 悬停 280ms 后用单个共享的 `.app-tooltip` 浮层展示，配色/圆角/毛玻璃完全跟随当前主题；
 * - `pointerout` / `pointerdown` / `wheel` / `keydown` / `blur` 时隐藏并还原 `title`。
 * - 需要保留原生行为的元素可加 `data-native-title`。
 */
const DELAY_MS = 280;
const GAP = 8;
const MARGIN = 8;

let tipEl: HTMLDivElement | null = null;
let activeEl: Element | null = null;
let timer: number | undefined;
let installed = false;

function ensureTip(): HTMLDivElement {
  if (tipEl && tipEl.isConnected) return tipEl;
  const el = document.createElement("div");
  el.className = "app-tooltip";
  el.setAttribute("role", "tooltip");
  el.setAttribute("aria-hidden", "true");
  document.body.appendChild(el);
  tipEl = el;
  return el;
}

function restoreTitle(el: Element): void {
  const saved = el.getAttribute("data-tip");
  if (saved !== null) {
    if (!el.hasAttribute("title")) el.setAttribute("title", saved);
    el.removeAttribute("data-tip");
  }
}

function hide(): void {
  if (timer !== undefined) {
    window.clearTimeout(timer);
    timer = undefined;
  }
  if (activeEl) {
    restoreTitle(activeEl);
    activeEl = null;
  }
  if (tipEl) {
    tipEl.classList.remove("is-open");
    tipEl.setAttribute("aria-hidden", "true");
  }
}

function position(anchor: Element, tip: HTMLDivElement): void {
  const rect = anchor.getBoundingClientRect();
  const tw = tip.offsetWidth;
  const th = tip.offsetHeight;
  const vw = window.innerWidth;
  const vh = window.innerHeight;

  let left = rect.left + rect.width / 2 - tw / 2;
  left = Math.max(MARGIN, Math.min(vw - tw - MARGIN, left));

  let top = rect.bottom + GAP;
  if (top + th > vh - MARGIN && rect.top - GAP - th >= MARGIN) {
    top = rect.top - GAP - th;
  } else {
    top = Math.max(MARGIN, Math.min(vh - th - MARGIN, top));
  }

  tip.style.left = `${Math.round(left)}px`;
  tip.style.top = `${Math.round(top)}px`;
}

function show(anchor: Element, text: string): void {
  if (!anchor.isConnected) {
    hide();
    return;
  }
  const tip = ensureTip();
  tip.textContent = text;
  tip.classList.remove("is-open");
  tip.style.left = "-9999px";
  tip.style.top = "-9999px";
  tip.setAttribute("aria-hidden", "false");
  position(anchor, tip);
  // 下一帧再淡入，确保位置已就绪且不产生位移闪烁
  window.requestAnimationFrame(() => {
    if (activeEl === anchor) tip.classList.add("is-open");
  });
}

function findAnchor(target: EventTarget | null): Element | null {
  if (!(target instanceof Element)) return null;
  const el = target.closest("[title], [data-tip]");
  if (!el || el.hasAttribute("data-native-title")) return null;
  return el;
}

export function installGlobalTooltip(): void {
  if (installed) return;
  installed = true;

  document.addEventListener(
    "pointerover",
    (e: PointerEvent) => {
      const anchor = findAnchor(e.target);
      if (!anchor) return;
      if (anchor === activeEl) return;
      hide();
      const text = (anchor.getAttribute("title") ?? anchor.getAttribute("data-tip") ?? "").trim();
      if (!text) return;
      anchor.setAttribute("data-tip", text);
      anchor.removeAttribute("title");
      activeEl = anchor;
      timer = window.setTimeout(() => {
        timer = undefined;
        if (activeEl === anchor) show(anchor, text);
      }, DELAY_MS);
    },
    true,
  );

  document.addEventListener(
    "pointerout",
    (e: PointerEvent) => {
      if (!activeEl) return;
      const related = e.relatedTarget;
      if (related instanceof Node && activeEl.contains(related)) return;
      if (e.target instanceof Node && activeEl.contains(e.target)) hide();
    },
    true,
  );

  document.addEventListener("pointerdown", hide, true);
  document.addEventListener("wheel", hide, { passive: true, capture: true });
  document.addEventListener("keydown", hide, true);
  window.addEventListener("blur", hide);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") hide();
  });
}
