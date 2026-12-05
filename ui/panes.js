"use strict";

// The source and result tabs share one resizable sidebar.
{
  const pane = document.getElementById("navigationPane");
  const sash = pane.querySelector(".sash");
  const container = pane.parentElement;
  let fraction = null;
  let drag = null;

  function bounds() {
    const width = container.clientWidth;
    const min = Math.min(210, width * 0.34);
    const max = Math.min(width * 0.58, width - Math.min(340, width * 0.47));
    return { width, min, max };
  }
  function sync() {
    const { width, min, max } = bounds();
    if (!width || !pane.offsetWidth) return;
    if (fraction !== null) {
      const pixels = Math.max(min, Math.min(max, width * fraction));
      document.body.style.setProperty("--nav-width", `${pixels}px`);
    }
    for (const [name, pixels] of [
      ["min", min],
      ["max", max],
      ["now", pane.offsetWidth],
    ]) {
      sash.setAttribute(
        `aria-value${name}`,
        Math.round((100 * pixels) / width),
      );
    }
    sash.setAttribute("aria-valuetext", `${pane.offsetWidth} 像素`);
  }
  function move(pixels) {
    const { width, min, max } = bounds();
    fraction = Math.max(min, Math.min(max, pixels)) / width;
    sync();
  }
  sash.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    sash.focus({ preventScroll: true });
    sash.setPointerCapture(event.pointerId);
    sash.classList.add("dragging");
    drag = {
      id: event.pointerId,
      initial: pane.offsetWidth,
      at: event.clientX,
    };
  });
  sash.addEventListener("pointermove", (event) => {
    if (drag?.id === event.pointerId)
      move(drag.initial + event.clientX - drag.at);
  });
  sash.addEventListener("lostpointercapture", () => {
    sash.classList.remove("dragging");
    drag = null;
  });
  sash.addEventListener("keydown", (event) => {
    const { min, max } = bounds();
    const step = event.shiftKey ? 48 : 12;
    const sizes = {
      ArrowLeft: pane.offsetWidth - step,
      ArrowRight: pane.offsetWidth + step,
      Home: min,
      End: max,
    };
    if (!Object.hasOwn(sizes, event.key)) return;
    event.preventDefault();
    event.stopPropagation();
    move(sizes[event.key]);
  });
  new ResizeObserver(sync).observe(container);
  sync();
}
