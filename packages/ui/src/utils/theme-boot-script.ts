/**
 * Inline script for the document head that applies a saved preference before first paint, so a forced
 * theme never flashes the other one. Keep it tiny and dependency-free; it runs before any bundle loads.
 */
export function themeBootScript(storageKey: string): string {
  return `var t="dark";try{var s=localStorage.getItem(${JSON.stringify(storageKey)});if(s==="light"||s==="dark"||s==="system")t=s}catch(e){}if(t==="system")delete document.documentElement.dataset.theme;else document.documentElement.dataset.theme=t`;
}
