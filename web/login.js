// 登录页上的一点小动作。没有这段脚本也能登录, 只是登录后总是回到看板的首页。
(function () {
  'use strict';
  var form = document.getElementById('login');
  if (!form) return;
  var button = form.querySelector('button');
  var label = button ? button.textContent : '';

  // 登录状态记在一个 Cookie 里。浏览器不让网站用 Cookie 的话, 密码输对了也还是回到这一页: 先把原因说明白
  var message = document.getElementById('message');
  if (message && !message.textContent && window.navigator && window.navigator.cookieEnabled === false) {
    message.textContent = '这个浏览器不允许网站使用 Cookie, 登录不了。请先在浏览器设置里允许, 再回来登录。';
  }

  form.addEventListener('submit', function () {
    // 地址栏里 ?market= 记着市场、# 后面记着原来要看的是哪一页: 交表单时一起带上,
    // 登录后回到原来那个市场、原来那一页。hash 只在浏览器里用, 不会发给看板服务。
    var hash = window.location.hash || '';
    var search = window.location.search || '';
    var market = '';
    var match = /[?&]market=([a-zA-Z0-9_-]{1,64})/.exec(search);
    if (match) market = '?market=' + encodeURIComponent(match[1]);
    var target = '/login' + market + (hash.length > 1 && hash.length < 2000 ? hash : '');
    if (target !== '/login') form.setAttribute('action', target);
    if (button) { button.disabled = true; button.textContent = '正在登录…'; }
  });

  // 从别的页面按"后退"回到这一页时, 按钮不能还停在"正在登录…"
  window.addEventListener('pageshow', function () {
    if (button) { button.disabled = false; button.textContent = label; }
  });
})();
