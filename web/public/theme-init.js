(function () {
  var allowed = ['metalheart', 'aluminum', 'modern-dark', 'modern-light'];
  try {
    var saved = window.localStorage.getItem('nd_theme');
    var theme = saved && allowed.indexOf(saved) !== -1 ? saved : 'metalheart';
    document.documentElement.setAttribute('data-theme', theme);
  } catch (e) {
    document.documentElement.setAttribute('data-theme', 'metalheart');
  }
})();
