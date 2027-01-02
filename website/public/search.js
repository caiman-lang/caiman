// Search page bootstrap: mount the static Pagefind UI when it is present.
// Pagefind serves its own script and styles from this origin; nothing here talks to the network.
(function () {
  function mount() {
    var host = document.getElementById('search');
    if (!host) return;
    if (typeof window.PagefindUI !== 'function') {
      host.textContent =
        'The search index is not in this build. Every page is still reachable from the navigation and from sitemap.xml.';
      return;
    }
    // eslint-disable-next-line no-new
    new window.PagefindUI({ element: '#search', showSubResults: true, resetStyles: false });
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', mount);
  } else {
    mount();
  }
})();
