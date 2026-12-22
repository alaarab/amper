// Loading for browser pages: tries a failed file again, then offers a reload. The engine uses
// this file itself. A page copies it into its own module script, because a separate file could
// fail like the ones it is there to load.

/** Waits before each further try, in milliseconds. */
export function amperRetryWaits() { return [500, 1500, 4000]; }

/** Fetches `url` and returns what `read` makes of the response. A request that fails or stops
 *  partway is tried again. Throws when the server refuses the file or every try fails. */
export async function amperLoad(url, read = response => response.arrayBuffer(), options = {}) {
  const waits = amperRetryWaits();
  for (let tries = 0; ; tries++) {
    let error, refused = false;
    try {
      // The browser may have kept an error page, so a further try asks the server.
      const response = await fetch(url, tries ? { ...options, cache: 'reload' } : options);
      if (response.ok) return await read(response);
      error = new Error(`${url} (HTTP ${response.status})`);
      refused = response.status < 500 && ![408, 425, 429].includes(response.status);
    } catch (failure) {
      error = failure;
    }
    if (refused || options.signal?.aborted || tries === waits.length) throw error;
    console.warn(`${url}: ${error}, trying again in ${waits[tries]} ms`);
    await new Promise(resolve => setTimeout(resolve, waits[tries]));
  }
}

/** Imports the engine's script. A browser can remember a failed import until the page reloads,
 *  so this first loads the script, and the small ones it imports, with `amperLoad`. */
export async function amperImport(url) {
  const address = new URL(url, document.baseURI).href;
  const source = await amperLoad(address, response => response.text());
  const parts = [...source.matchAll(/^import\b[^'"]*['"](\.[^'"]+)['"]/gm)];
  await Promise.all(parts.map(part => amperLoad(new URL(part[1], address).href, response => response.text())));
  try {
    return await import(address);
  } catch (error) {
    console.warn(`${address}: ${error}, trying again`);
    return import(`${address}?retry=1`);
  }
}

/** Shows a message with a reload button, once. */
export function amperLoadFailed(message = 'Part of the game did not load. Check your connection, then reload.') {
  if (!document.body || document.querySelector('[data-amper-load-failed]')) return;
  const bar = document.createElement('div');
  bar.setAttribute('role', 'alert');
  bar.dataset.amperLoadFailed = '';
  bar.style.cssText = 'position:fixed;left:50%;bottom:24px;transform:translateX(-50%);z-index:2147483647;box-sizing:border-box;width:max-content;max-width:calc(100vw - 24px);display:flex;flex-wrap:wrap;gap:12px;align-items:center;justify-content:center;padding:14px 18px;border:1px solid #fff6;border-radius:8px;background:#16191f;color:#fff;font:16px/1.4 system-ui,sans-serif';
  const text = document.createElement('span');
  text.textContent = message;
  const button = (label, style, action) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.textContent = label;
    button.style.cssText = 'min-height:44px;padding:8px 18px;border-radius:6px;font:inherit;cursor:pointer;' + style;
    button.onclick = action;
    return button;
  };
  bar.append(text,
    button('Reload', 'border:0;background:#fff;color:#16191f;font-weight:600', () => location.reload()),
    button('Dismiss', 'border:1px solid #fff6;background:none;color:#fff', () => bar.remove()));
  // The game listens for clicks and keys on the whole page.
  for (const type of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'keydown', 'keyup', 'touchstart', 'touchend'])
    bar.addEventListener(type, event => event.stopPropagation());
  document.body.append(bar);
}
