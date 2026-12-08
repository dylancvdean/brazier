const markdown = document.getElementById('markdown');
const parser = new marked.Marked({ gfm: true });
parser.use({ renderer: { html: () => '' } });
const extensions = [
  { name: 'displayMath', level: 'block', pattern: /^(?:\$\$([\s\S]+?)\$\$|\\\[([\s\S]+?)\\\])[ \t]*(?:\n|$)/ },
  { name: 'inlineMath', level: 'inline', pattern: /^(?:\\\((.+?)\\\)|\$(?!\s|\$)([^$\n]+?)\$(?![\d$]))/ }
];

parser.use({ extensions: extensions.map(({ name, level, pattern }) => ({
  name, level,
  start(source) {
    return source.search(level === 'block' ? /\$\$|\\\[/ : /\$|\\\(/);
  },
  tokenizer(source) {
    const match = pattern.exec(source);
    if (match) return { type: name, raw: match[0], tex: match[1] ?? match[2] };
  },
  renderer(token) {
    const element = document.createElement(level === 'block' ? 'div' : 'span');
    katex.render(token.tex, element, { displayMode: level === 'block', trust: false, throwOnError: false, maxExpand: 1000, maxSize: 20 });
    return element.outerHTML;
  }
})) });

window.renderMarkdown = async (source) => {
  markdown.innerHTML = DOMPurify.sanitize(parser.parse(source), {
    USE_PROFILES: { html: true, svg: true, mathMl: true },
    FORBID_TAGS: ['form', 'iframe', 'img', 'style', 'video', 'audio'],
    ADD_TAGS: ['annotation'],
    ADD_ATTR: ['encoding']
  });
  markdown.querySelectorAll('input').forEach(input => { input.disabled = true; });
  await document.fonts.ready;
  return markdown.getBoundingClientRect().height;
};

new ResizeObserver(() => {
  window.webkit.messageHandlers.markdownHeight.postMessage(markdown.getBoundingClientRect().height);
}).observe(markdown);
