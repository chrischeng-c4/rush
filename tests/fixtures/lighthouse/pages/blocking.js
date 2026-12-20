// A render-blocking script with one long task.
const started = performance.now();
while (performance.now() - started < 250) {}
performance.mark('fixture-mark');
console.error('fixture console error');
navigator.geolocation.getCurrentPosition(() => {}, () => {});
Notification.requestPermission();
