import { defineConfig, type Plugin } from 'vite';

/**
 * 빌드 결과를 index.html 하나로 합친다 (JS·CSS 인라인).
 * 맥 앱은 file:// 로 번들을 여는데, file:// 에서는 외부 모듈 스크립트가 막히는 웹뷰가 있어서
 * 파일 하나로 만들어 두는 편이 어디서든(에이전트 내장·file://·appassets·127.0.0.1) 안전하다.
 */
function inlineAll(): Plugin {
  return {
    name: 'taildesk-inline-all',
    apply: 'build',
    enforce: 'post',
    generateBundle(_opts, bundle) {
      const html = Object.values(bundle).find((f) => f.type === 'asset' && f.fileName === 'index.html');
      if (!html || html.type !== 'asset') return;
      let src = String(html.source);
      for (const [name, file] of Object.entries(bundle)) {
        if (file.type === 'chunk' && file.isEntry) {
          const code = file.code.replace(/<\/script/gi, '<\\/script');
          const re = new RegExp(`<script[^>]*src="[^"]*${escapeRe(file.fileName)}"[^>]*></script>`);
          src = src.replace(re, () => `<script type="module">${code}</script>`);
          delete bundle[name];
        } else if (file.type === 'asset' && file.fileName.endsWith('.css')) {
          const css = String(file.source).replace(/<\/style/gi, '<\\/style');
          const re = new RegExp(`<link[^>]*href="[^"]*${escapeRe(file.fileName)}"[^>]*>`);
          src = src.replace(re, () => `<style>${css}</style>`);
          delete bundle[name];
        }
      }
      html.source = src;
    },
  };
}

function escapeRe(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

export default defineConfig({
  // 상대 경로: 에이전트 '/' · file:// · appassets · 127.0.0.1 어디서 열어도 동작
  base: './',
  build: {
    target: 'es2020',
    outDir: 'dist',
    emptyOutDir: true,
    assetsInlineLimit: 100_000,
    modulePreload: false,
    cssCodeSplit: false,
    reportCompressedSize: true,
  },
  server: {
    host: true,
    port: 5173,
  },
  plugins: [inlineAll()],
});
