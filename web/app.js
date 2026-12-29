const $ = (id) => document.getElementById(id);

// Keeps one download button in sight at all times.
new IntersectionObserver(([e]) => ($("sticky").hidden = e.isIntersecting)).observe($("get"));

// The Mac link shows up once that version has been published.
fetch("/descargas/Pulso-mac.zip", { method: "HEAD" }).then((r) => {
  $("mac").hidden = !(r.ok && r.headers.get("content-type") === "application/zip");
}).catch(() => {});

const tick = () => ($("clock").textContent = new Date().toLocaleTimeString("es-CL", { hour: "2-digit", minute: "2-digit", hour12: false }));
tick();
setInterval(tick, 10000);

// The widget can be dragged, like the real one.
const widget = $("widget"), desk = $("desk");
let grab;
widget.addEventListener("pointerdown", (e) => {
  const r = widget.getBoundingClientRect();
  grab = [e.clientX - r.left, e.clientY - r.top];
  widget.setPointerCapture(e.pointerId);
  widget.classList.add("held");
  $("hint").style.opacity = 0;
});
widget.addEventListener("pointermove", (e) => {
  if (!grab) return;
  const d = desk.getBoundingClientRect();
  const clamp = (v, max) => Math.max(0, Math.min(v, max));
  widget.style.right = widget.style.bottom = "auto";
  widget.style.left = clamp(e.clientX - d.left - grab[0], d.width - widget.offsetWidth) + "px";
  widget.style.top = clamp(e.clientY - d.top - grab[1], d.height - document.querySelector(".taskbar").offsetHeight - widget.offsetHeight) + "px";
});
const drop = () => { grab = null; widget.classList.remove("held"); };
widget.addEventListener("pointerup", drop);
widget.addEventListener("pointercancel", drop);
