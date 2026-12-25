const ICON_BODY = `<defs>
    <linearGradient id="agyro-bar" x1="64" y1="14" x2="64" y2="68" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#4285F4"/>
      <stop offset="35%" stop-color="#EA4335"/>
      <stop offset="70%" stop-color="#FBBC05"/>
      <stop offset="100%" stop-color="#34A853"/>
    </linearGradient>
    <linearGradient id="agyro-orbit" x1="45" y1="88" x2="83" y2="104" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FBBC05"/>
      <stop offset="100%" stop-color="#34A853"/>
    </linearGradient>
  </defs>
  <rect x="53" y="14" width="22" height="54" rx="11" fill="url(#agyro-bar)"/>
  <circle cx="64" cy="96" r="18" stroke="#9AA0A6" stroke-opacity="0.45" stroke-width="2"/>
  <ellipse cx="64" cy="96" rx="19" ry="8" transform="rotate(35 64 96)" stroke="#4285F4" stroke-width="3"/>
  <ellipse cx="64" cy="96" rx="19" ry="8" transform="rotate(-35 64 96)" stroke="url(#agyro-orbit)" stroke-width="3"/>
  <circle cx="64" cy="96" r="5.5" fill="#EA4335"/>
  <circle cx="62.2" cy="94.2" r="1.6" fill="#FFFFFF" fill-opacity="0.9"/>`;

export const AGYRO_ICON_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" fill="none">\n  ${ICON_BODY}\n</svg>`;

export function agyroIconSvg(size = 22) {
  const s = Number(size) > 0 ? Number(size) : 22;
  return `<svg class="brand-icon" width="${s}" height="${s}" aria-hidden="true" viewBox="0 0 128 128" fill="none">\n  ${ICON_BODY}\n</svg>`;
}
