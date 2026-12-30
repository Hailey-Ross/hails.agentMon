// Theme before first paint: auto follows the system; the choice is remembered.
(function () {
  var t = localStorage.getItem('am-theme') || 'auto';
  var dark = t === 'dark' || (t === 'auto' && matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
})();
