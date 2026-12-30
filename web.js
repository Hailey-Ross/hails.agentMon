// The web dashboard's loader (orchestrate.hails.app): the same page as the widget, fed from the site's read API
// instead of the app. Does nothing inside the widget.
(function () {
  if (window.AGENTMON_APP) return;
  document.documentElement.classList.add('web');
  const get = (url) => fetch(url, { credentials: 'same-origin', cache: 'no-store' }).then((r) => {
    if (r.status === 401) { location.href = '/login'; throw new Error('signed out'); }
    if (!r.ok) throw new Error(r.status);
    return r.json();
  });
  let slowAt = null;
  async function pull() {
    try {
      const d = await get('/v1/latest');
      if (d.slow && d.slow.generated !== slowAt && window.agentMonSlow) { slowAt = d.slow.generated; window.agentMonSlow(d.slow); }
      if (d.live && window.agentMonLive) window.agentMonLive(d.live);
    } catch (e) { /* the freshness chip shows the data's age */ }
  }
  // board.js calls this where the widget would message the app.
  window.AGENTMON_WEB = (m) => {
    if (m === 'ready' || m === 'refresh') pull();
    else if (m.startsWith('history:')) {
      const day = m.slice(8);
      get('/v1/history' + (day ? '?day=' + encodeURIComponent(day) : '')).then((h) => window.agentMonHistory && window.agentMonHistory(h), () => {});
    }
  };
  setInterval(() => { if (!document.hidden) pull(); }, 5000);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) pull(); });
})();
