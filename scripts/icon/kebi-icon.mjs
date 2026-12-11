// Compone a Kebi (capas de resources/brand/kebi) en un SVG estático para el icono de KebiLive.
import { readFileSync, writeFileSync } from "node:fs";
const A = new URL("../../resources/brand/kebi/", import.meta.url);
const img = (n) => `data:image/webp;base64,${readFileSync(new URL(n, A)).toString("base64")}`;
const C = { ink: "#000000", led: "#FFE4E8", neon: "#F61E37", skin: "#FFFEFE" };
const L = { x: 385, y: 565, r: 86 }, R = { x: 639, y: 566, r: 86 };
const open = Number(process.argv[3] ?? 0.55);
function led(l, sign) {
  const ex = l.x, ey = l.y + 4, rx = 26, ry = 30;
  const edge = ey - ry + (1 - open) * 2 * ry;
  const p = Math.tan((8 * sign * Math.PI) / 180);
  const id = sign > 0 ? "L" : "R";
  return `<clipPath id="lid${id}"><path d="M${ex - 40} ${edge - p * 40} L${ex + 40} ${edge + p * 40} L${ex + 40} ${ey + 60} L${ex - 40} ${ey + 60} Z"/></clipPath>
  <g filter="url(#glow)"><g clip-path="url(#lid${id})"><ellipse cx="${ex}" cy="${ey}" rx="${rx}" ry="${ry}" fill="${C.led}"/></g></g>`;
}
function lens(l, sign) {
  const id = sign > 0 ? "L" : "R";
  return `<clipPath id="lens${id}"><circle cx="${l.x}" cy="${l.y}" r="${l.r}"/></clipPath>
  <g clip-path="url(#lens${id})">
    <circle cx="${l.x}" cy="${l.y}" r="${l.r}" fill="#9E0A1C"/><circle cx="${l.x}" cy="${l.y - 11}" r="${l.r - 4}" fill="${C.neon}"/>
    <circle cx="${l.x}" cy="${l.y}" r="${l.r}" fill="#2B0008" opacity="0.22"/>
    ${led(l, sign)}
    <rect x="${l.x - 90}" y="${l.y - 110}" width="18" height="220" fill="#FFFFFF" opacity="0.55" transform="rotate(25 ${l.x - 80} ${l.y})"/>
  </g>`;
}
function frame() {
  const shine = (l) => { const r = l.r - 18, a0 = (205 * Math.PI) / 180, a1 = (250 * Math.PI) / 180;
    const p = (a) => `${(l.x + r * Math.cos(a)).toFixed(1)} ${(l.y + r * Math.sin(a)).toFixed(1)}`;
    return `<path d="M${p(a0)} A${r} ${r} 0 0 1 ${p(a1)}" stroke="#FFFFFF" stroke-width="7" opacity="0.55"/>`; };
  return `<g fill="none" stroke="${C.ink}" stroke-linecap="round">${shine(L)}${shine(R)}
    <path d="M${L.x + L.r - 4} ${L.y - 6} Q512 ${L.y - 30} ${R.x - R.r + 4} ${R.y - 6}" stroke-width="12"/>
    <path d="M${L.x - L.r} ${L.y - 14} L${L.x - L.r - 34} ${L.y - 18}" stroke-width="14"/>
    <path d="M${R.x + R.r} ${R.y - 14} L${R.x + R.r + 34} ${R.y - 18}" stroke-width="14"/>
    <circle cx="${L.x}" cy="${L.y}" r="${L.r}" stroke-width="13"/><circle cx="${R.x}" cy="${R.y}" r="${R.r}" stroke-width="13"/></g>`;
}
const ring = `<g fill="none" stroke="${C.neon}">
  <circle cx="512" cy="540" r="400" stroke-width="15" stroke-dasharray="620 60 540 50 1180 63"/>
  <circle cx="512" cy="540" r="372" stroke-width="4" stroke-dasharray="4 18" opacity="0.55"/>
  <g stroke-width="13"><path d="M14 636 H90 M34 664 H90"/><path d="M934 590 H1010 M934 618 H990"/></g></g>
  <g filter="url(#glow)"><circle cx="959" cy="719" r="26" fill="${C.neon}"/></g>`;
const mouth = `<g fill="none" stroke="${C.ink}" stroke-width="8" stroke-linecap="round" stroke-linejoin="round">
  <ellipse cx="511" cy="666" rx="28" ry="17" fill="${C.skin}" stroke="none"/><path d="M493 672 L511 658 L529 672"/></g>`;
const withRing = process.argv[2] !== "head";
// Sin anillo: se recorta a la cabeza para que se lea a 16-32 px.
const vb = withRing ? "0 0 1024 1024" : "80 70 864 864";
const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${vb}" width="1024" height="1024">
<defs><filter id="glow" x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur stdDeviation="5" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs>
${withRing ? ring : ""}
<image href="${img("gafas-coletaL.webp")}" x="95" y="86" width="303" height="321"/>
<image href="${img("gafas-coletaR.webp")}" x="626" y="86" width="303" height="321"/>
<image href="${img("chibi-cuerpo.webp")}" x="0" y="0" width="1024" height="1024"/>
${mouth}${lens(L, 1)}${lens(R, -1)}${frame()}
<image href="${img("chibi-pelo-gafas.webp")}" x="299" y="459" width="426" height="46"/>
</svg>`;
writeFileSync(process.argv[4], `<!doctype html><html><head><style>html,body{margin:0;background:transparent}svg{display:block}</style></head><body>${svg}</body></html>`);
