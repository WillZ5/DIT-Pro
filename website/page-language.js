{
  const requested = new URLSearchParams(location.search).get('lang');
  let saved;
  try { saved = localStorage.getItem('dit-pro-lang'); } catch (_) { /* optional */ }
  const chosen = requested === 'en' || requested === 'zh' ? requested : saved || navigator.language;
  if (/^zh(?:-|$)/i.test(chosen)) {
    const page = document.documentElement;
    page.lang = 'zh-CN';
    document.title = page.dataset.titleZh;
  }
}
