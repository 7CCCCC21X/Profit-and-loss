// 只管系统通知的后台小程序: 安卓的浏览器不让网页自己发通知, 要经过它(见 alerts.js 的 PB.notify)。
// 不缓存页面, 也不拦截任何请求 —— 看板更新以后不会因为它看到旧页面。
self.addEventListener('install', function () { self.skipWaiting(); });
// 点了通知: 回到开着的那个看板页面; 都关掉了就打开一个
self.addEventListener('notificationclick', function (event) {
  event.notification.close();
  event.waitUntil(self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then(function (pages) {
    return pages.length && pages[0].focus ? pages[0].focus() : self.clients.openWindow('../');
  }));
});
