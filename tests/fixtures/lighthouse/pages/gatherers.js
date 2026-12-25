const root = document.getElementById('host').attachShadow({mode: 'open'});
root.innerHTML = '<img src="/large.png?shadow" width="10"><input name="shadowed">';
function never() { return 1; }
console.log('not kept');
console.warn('a warning', 1, null, undefined, {}, [], new Map(), Symbol('s'), () => 1);
console.error(new Error('an error object'));
setTimeout(() => Promise.resolve().then(() => console.error('later')), 0);
setTimeout(() => { throw new TypeError('thrown later'); }, 10);
// Each of these keeps the page out of the back and forward cache.
navigator.locks.request('held', () => new Promise(() => {}));
new SharedWorker(URL.createObjectURL(new Blob([''], {type: 'text/javascript'})));
new RTCPeerConnection().createDataChannel('held');
addEventListener('unload', () => {});
// A worker that fails: its stack is part of the console messages.
new Worker('/worker.js');
// With `no-store`, this gives the reason why the page is not kept.
new WebSocket('ws://127.0.0.1:1/');
