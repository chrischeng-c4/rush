// Moves the content down after it was painted: a layout shift.
setTimeout(() => {
  const banner = document.createElement('div');
  banner.id = 'banner';
  document.body.prepend(banner);
}, 300);
window.addEventListener('unload', () => {});
