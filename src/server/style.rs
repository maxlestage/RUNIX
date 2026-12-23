//! The stylesheet of the site, served at `/site.css`. It is written here so that the
//! whole site stays in Rust, and so that repetitive rules are generated instead of
//! copied. Mobile first: the base rules are for a phone, wider screens add to them.
//!
//! Nothing may ever scroll sideways: grids use `minmax(0, 1fr)`, long words wrap, and
//! every decorative layer larger than the screen lives in a box that clips it.

use std::sync::OnceLock;

/// The stylesheet.
pub fn css() -> &'static str {
    static CSS: OnceLock<String> = OnceLock::new();
    CSS.get_or_init(|| {
        let mut css = String::with_capacity(
            BASE.len()
                + PARTS.len()
                + PAGES.len()
                + LAB.len()
                + APPLE.len()
                + MAC.len()
                + PLANF.len()
                + 4096,
        );
        css.push_str(BASE);
        css.push_str(PARTS);
        css.push_str(PAGES);
        css.push_str(LAB);
        css.push_str(APPLE);
        css.push_str(MAC);
        css.push_str(PLANF);
        // The lines of a code sample appear one after the other.
        for line in 1..=34 {
            css.push_str(&format!(
                ".window__panel .ln:nth-child({line}){{animation-delay:{}ms}}",
                line * 28
            ));
        }
        css.push_str(MOTION);
        css
    })
}

const BASE: &str = r##"
@font-face{font-family:"Inter";src:url(fonts/inter.woff2) format("woff2");font-weight:400 700;font-display:swap}
@font-face{font-family:"Space Grotesk";src:url(fonts/space-grotesk.woff2) format("woff2");font-weight:500 700;font-display:swap}
@font-face{font-family:"JetBrains Mono";src:url(fonts/jetbrains-mono.woff2) format("woff2");font-weight:400 600;font-display:swap}
:root{
--bg:#06090b;--bg2:#0a0f12;--panel:#0e1418;--line:#1a252c;--line2:#27353e;
--fg:#e8f1f2;--muted:#93a4ae;--dim:#7a8c96;
--green:#00ff9d;--teal:#19e3d2;--amber:#ffc24b;--red:#ff5468;--blue:#5aa9ff;--violet:#b48cff;--orange:#ff9d5c;
--grad:linear-gradient(100deg,#00ff9d,#19e3d2);
--font:"Inter",system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;
--display:"Space Grotesk","Inter",system-ui,sans-serif;
--mono:"JetBrains Mono",ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;
--r:16px;--gap:20px;--pad:max(var(--gap),env(safe-area-inset-left),env(safe-area-inset-right));--ease:cubic-bezier(.2,.7,.2,1);
color-scheme:dark}
*,*::before,*::after{box-sizing:border-box}
html{-webkit-text-size-adjust:100%;text-size-adjust:100%;scroll-padding-top:88px;background:var(--bg);overflow-x:hidden;overflow-x:clip}
body{margin:0;min-width:0;font:400 16px/1.6 var(--font);color:var(--fg);background:var(--bg);overflow-x:hidden;overflow-x:clip;overflow-wrap:break-word;-webkit-font-smoothing:antialiased;-webkit-tap-highlight-color:transparent}
/* Smooth scrolling for the links of the page only: a page opened on an anchor jumps there at once. */
html.hydrated{scroll-behavior:smooth}
html.menu-open,html.menu-open body{overflow:hidden}
img,svg,canvas{max-width:100%}
[hidden]{display:none!important}
::selection{background:rgba(0,255,157,.3);color:#fff}
:focus-visible{outline:2px solid var(--green);outline-offset:3px;border-radius:6px}
a{color:inherit}
h1,h2,h3,p{margin:0}
.site{position:relative;max-width:100%;overflow-x:hidden;overflow-x:clip}
.wrap{width:100%;max-width:1200px;margin:0 auto;padding:0 var(--pad)}
.skip{position:fixed;left:12px;top:-80px;z-index:90;padding:12px 16px;border-radius:12px;background:var(--green);color:#02130c;font-weight:600;text-decoration:none;transition:top .2s}
.skip:focus{top:12px}
.progress{position:fixed;top:0;left:0;right:0;height:2px;z-index:70;background:var(--grad);transform-origin:left;transform:scaleX(var(--scroll,0))}
.icon{display:inline-flex;width:20px;height:20px;flex:none}
.icon svg{width:100%;height:100%;display:block}
.grad{background:var(--grad);-webkit-background-clip:text;background-clip:text;color:transparent}
.note{margin:10px 2px 0;font:400 11.5px/1.5 var(--mono);color:var(--dim)}

/* Header */
.top{position:fixed;top:0;left:0;right:0;z-index:50;padding:env(safe-area-inset-top) env(safe-area-inset-right) 0 env(safe-area-inset-left);transition:transform .45s var(--ease)}
.top.is-hidden{transform:translateY(-120%)}
html.menu-open .top{transform:none}
.top__in{position:relative;display:flex;align-items:center;gap:10px;height:60px;max-width:1240px;margin:10px 10px 0;padding:0 8px 0 12px;border:1px solid transparent;border-radius:18px;transition:border-color .3s}
.top__in::before{content:"";position:absolute;inset:0;z-index:-1;border-radius:inherit;background:rgba(8,12,15,.74);-webkit-backdrop-filter:blur(14px) saturate(1.4);backdrop-filter:blur(14px) saturate(1.4);opacity:0;transition:opacity .3s}
.top.is-scrolled .top__in{border-color:var(--line)}
.top.is-scrolled .top__in::before{opacity:1}
html.menu-open .top__in{border-color:transparent}
html.menu-open .top__in::before{opacity:0}
.brand{display:inline-flex;align-items:center;gap:10px;text-decoration:none;color:var(--fg);min-height:44px}
.mark{display:inline-flex;width:34px;height:34px;flex:none}
.mark svg{width:100%;height:100%}
.mark__lane,.mark__run{stroke-dasharray:1;stroke-dashoffset:1;animation:draw 1s var(--ease) forwards}
.mark__lane:nth-child(2){animation-delay:.12s}
.mark__lane:nth-child(3){animation-delay:.24s}
.mark__run{animation-delay:.55s}
.brand__name{font:700 19px/1 var(--display);letter-spacing:.07em}
.top__nav{display:none;gap:2px;margin-left:16px}
.top__nav a{position:relative;padding:9px 10px;border-radius:10px;color:var(--muted);text-decoration:none;font-weight:500;font-size:14.5px;transition:color .2s}
.top__nav a::after{content:"";position:absolute;left:10px;right:10px;bottom:4px;height:1.5px;background:var(--green);transform:scaleX(0);transform-origin:left;transition:transform .35s var(--ease)}
.top__nav a:hover,.top__nav a.is-current{color:var(--fg)}
.top__nav a:hover::after,.top__nav a.is-current::after{transform:scaleX(1)}
.top__tools{margin-left:auto;display:flex;align-items:center;gap:8px}
.top .langs--top,.top .top__repo{display:none}
.burger{appearance:none;position:relative;display:grid;place-items:center;width:44px;height:44px;padding:0;border:1px solid var(--line2);border-radius:13px;background:rgba(14,20,24,.8);cursor:pointer}
.burger span{position:absolute;width:18px;height:2px;border-radius:2px;background:var(--fg);transition:transform .45s var(--ease),opacity .2s}
.burger span:nth-child(1){transform:translateY(-6px)}
.burger span:nth-child(3){transform:translateY(6px)}
.burger.is-open span:nth-child(1){transform:rotate(45deg)}
.burger.is-open span:nth-child(2){opacity:0}
.burger.is-open span:nth-child(3){transform:rotate(-45deg)}
.drawer{position:fixed;inset:0;z-index:-1;display:flex;flex-direction:column;justify-content:space-between;gap:28px;padding:96px 24px 28px;overflow-y:auto;background:rgba(6,9,11,.97);-webkit-backdrop-filter:blur(18px);backdrop-filter:blur(18px);visibility:hidden;clip-path:circle(0 at calc(100% - 40px) 40px);transition:clip-path .55s var(--ease),visibility 0s .55s}
.drawer.is-open{visibility:visible;clip-path:circle(160% at calc(100% - 40px) 40px);transition:clip-path .7s var(--ease)}
.drawer__nav{display:grid}
.drawer__link{display:flex;align-items:center;gap:14px;padding:12px 2px;border-bottom:1px solid var(--line);font:700 clamp(23px,7vw,32px)/1.1 var(--display);color:var(--fg);text-decoration:none;opacity:0;transform:translateY(20px);transition:opacity .3s,transform .3s}
.drawer__foot{display:grid;gap:14px;opacity:0;transform:translateY(20px);transition:opacity .3s,transform .3s}
.drawer.is-open .drawer__link,.drawer.is-open .drawer__foot{opacity:1;transform:none;transition:opacity .5s calc(var(--i)*70ms + 160ms),transform .6s var(--ease) calc(var(--i)*70ms + 160ms)}
.drawer__num{font:500 12px var(--mono);color:var(--green)}
.drawer__link .icon{margin-left:auto;color:var(--dim)}
.drawer__link.is-current{color:var(--green)}
.drawer__langs{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px}
.drawer__langs a{display:grid;place-items:center;min-height:48px;border:1px solid var(--line2);border-radius:12px;color:var(--muted);text-decoration:none;font-weight:600;font-size:14px}
.drawer__langs a.is-current{border-color:var(--green);color:var(--green)}
.langs{position:relative;display:inline-grid;grid-template-columns:repeat(3,minmax(0,1fr));padding:3px;border:1px solid var(--line2);border-radius:12px;background:var(--bg)}
.langs__pill{position:absolute;top:3px;bottom:3px;left:3px;width:calc((100% - 6px)/3);border-radius:9px;background:rgba(0,255,157,.13);border:1px solid rgba(0,255,157,.35);transform:translateX(calc(var(--idx)*100%))}
.langs a{position:relative;display:grid;place-items:center;min-width:42px;min-height:34px;font:600 12px var(--mono);color:var(--muted);text-decoration:none;transition:color .2s}
.langs a:hover,.langs a.is-current{color:var(--green)}
.langs--foot a{min-width:60px;min-height:44px}

/* Buttons, badges, chips */
.btn{--tx:0px;--ty:0px;position:relative;isolation:isolate;display:inline-flex;align-items:center;justify-content:center;gap:10px;max-width:100%;min-height:48px;padding:8px 20px;overflow:hidden;border:1px solid var(--line2);border-radius:14px;background:rgba(255,255,255,.03);color:var(--fg);font:600 15px/1.2 var(--font);text-align:center;text-decoration:none;cursor:pointer;transform:translate(var(--tx),var(--ty));transition:transform .4s var(--ease),border-color .25s,background .25s,color .25s,opacity .25s}
.btn::after{content:"";position:absolute;inset:0;z-index:-1;background:linear-gradient(105deg,transparent 35%,rgba(255,255,255,.3) 50%,transparent 65%);transform:translateX(-120%)}
.btn:hover::after{animation:shine .9s var(--ease)}
.btn:active{transform:translate(var(--tx),var(--ty)) scale(.97)}
.btn .icon{width:18px;height:18px}
.btn--primary{border-color:transparent;background:var(--grad);color:#02130c;animation:halo 3.4s ease-in-out infinite}
.btn--ghost:hover{border-color:var(--green);color:var(--green)}
.btn--warn{border-color:rgba(255,194,75,.55);background:rgba(255,194,75,.12);color:var(--amber);animation:nudge 1.6s ease-in-out infinite}
.btn--sm{min-height:42px;padding:6px 14px;border-radius:12px;font-size:13.5px}
.btn--lg{min-height:54px;padding:10px 24px;font-size:16px}
.btn--block{width:100%}
.btn[disabled]{opacity:.45;cursor:not-allowed;animation:none}
.btn--toggle[aria-pressed="true"]{border-color:var(--red);background:rgba(255,84,104,.12);color:var(--red)}
.badge{display:inline-flex;align-items:center;gap:9px;max-width:100%;padding:7px 12px;border:1px solid var(--line2);border-radius:999px;background:rgba(14,20,24,.75);font:500 12px/1.35 var(--mono);color:var(--muted)}
.badge__dot{width:8px;height:8px;flex:none;border-radius:50%;background:var(--green);animation:beat 1.8s infinite}
.chips{list-style:none;margin:0;padding:0;display:flex;flex-wrap:wrap;gap:8px}
.chips li{max-width:100%;padding:7px 12px;border:1px solid var(--line2);border-radius:999px;background:rgba(255,255,255,.02);font-size:13.5px;line-height:1.35;overflow-wrap:anywhere}
.chips--mono li{font:500 12px/1.4 var(--mono)}
.chips--wave li{animation:wave 6s ease-in-out infinite;animation-delay:calc(var(--i)*.28s)}
.link{display:inline-flex;align-items:center;gap:8px;min-height:44px;color:var(--green);font-weight:600;text-decoration:none}
.link .icon{transition:transform .3s var(--ease)}
.link:hover .icon{transform:translateX(6px)}
.more{margin-top:24px}
.more--actions{display:flex;flex-wrap:wrap;gap:10px}
.more--actions .btn{flex:1 1 200px}

/* Sections */
.section{position:relative;padding:72px 0;overflow-x:hidden;overflow-x:clip}
.section--alt{background:linear-gradient(180deg,transparent,rgba(14,20,24,.75) 14%,rgba(14,20,24,.75) 86%,transparent)}
.head{max-width:780px;margin-bottom:32px}
.eyebrow{display:flex;align-items:center;gap:10px;margin-bottom:16px;font:500 12px/1.3 var(--mono);letter-spacing:.14em;text-transform:uppercase;color:var(--green)}
.eyebrow__num{color:var(--dim)}
.eyebrow__num::after{content:"";display:inline-block;width:26px;height:1px;margin-left:10px;vertical-align:middle;background:var(--line2)}
.title{font:700 clamp(28px,7.6vw,50px)/1.08 var(--display);letter-spacing:-.022em;text-wrap:balance}
.lead{max-width:64ch;margin-top:16px;color:var(--muted);font-size:clamp(16px,4.2vw,18px);text-wrap:pretty}
.sub{margin:32px 0 14px;font:600 16px/1.3 var(--display)}
.grid{display:grid;gap:14px;grid-template-columns:minmax(0,1fr)}
.split{display:grid;gap:36px;grid-template-columns:minmax(0,1fr);align-items:center}
.split--top{align-items:start;margin-top:36px}
.split .head{margin-bottom:0}
.split .head+.chips{margin-top:24px}
.split--flip>:first-child{order:2}
.card,.module,.runner,.scan,.signature,.strategy,.phase__card{position:relative;overflow:hidden;padding:20px;border:1px solid var(--line);border-radius:var(--r);background:linear-gradient(180deg,var(--panel),var(--bg2));transition:border-color .3s,transform .45s var(--ease),box-shadow .3s}
.spot::before{content:"";position:absolute;inset:0;pointer-events:none;background:radial-gradient(260px circle at var(--mx,50%) var(--my,-30%),rgba(0,255,157,.13),transparent 70%);opacity:0;transition:opacity .35s}
.spot:hover{border-color:rgba(0,255,157,.38)}
.spot:hover::before{opacity:1}
.card h3,.module h3{display:flex;flex-direction:column;gap:4px;margin:16px 0 8px;font:700 19px/1.2 var(--display)}
h3 small{font:500 11px/1 var(--mono);letter-spacing:.18em;color:var(--green)}
.card p,.signature p,.strategy p{color:var(--muted);font-size:15px}
.card__num{font:600 12px var(--mono);color:var(--dim)}
.card--line h3{margin-top:10px}
.card--line::after{content:"";position:absolute;left:0;top:0;width:100%;height:2px;background:var(--grad);transform:scaleX(0);transform-origin:left;transition:transform .8s var(--ease) .25s}
.card--line.in::after{transform:scaleX(1)}
.checks{list-style:none;margin:24px 0 0;padding:0;display:grid;gap:12px}
.checks li{display:flex;align-items:flex-start;gap:12px}
.checks .icon{width:22px;height:22px;margin-top:1px;padding:4px;border-radius:50%;background:rgba(0,255,157,.12);color:var(--green)}
.window,.term,.sim{overflow:hidden;border:1px solid var(--line2);border-radius:18px;background:var(--bg2);box-shadow:0 30px 80px -44px rgba(25,227,210,.45)}
.window__bar,.term__bar{display:flex;align-items:center;gap:7px;min-height:46px;padding:8px 14px;border-bottom:1px solid var(--line)}
.window__bar>span,.term__bar>span{width:10px;height:10px;flex:none;border-radius:50%;background:#ff5f57;opacity:.75}
.window__bar>span:nth-child(2),.term__bar>span:nth-child(2){background:#febc2e}
.window__bar>span:nth-child(3),.term__bar>span:nth-child(3){background:#28c840}
.window__bar em,.term__bar em{min-width:0;margin-left:8px;overflow:hidden;font:500 12px var(--mono);font-style:normal;color:var(--muted);white-space:nowrap;text-overflow:ellipsis}
.tabs{position:relative;display:grid;grid-template-columns:repeat(var(--tabs),minmax(0,1fr));width:100%;padding:3px;border:1px solid var(--line);border-radius:12px;background:var(--bg)}
.tabs__pill{position:absolute;top:3px;bottom:3px;left:3px;width:calc((100% - 6px)/var(--tabs));border:1px solid rgba(0,255,157,.32);border-radius:9px;background:rgba(0,255,157,.12);transform:translateX(calc(var(--tab)*100%));transition:transform .5s var(--ease)}
.tabs__tab{appearance:none;position:relative;min-height:38px;padding:8px 4px;overflow:hidden;border:0;background:none;color:var(--muted);font:500 12px var(--mono);white-space:nowrap;text-overflow:ellipsis;cursor:pointer;transition:color .25s}
.tabs__tab.is-active{color:var(--green)}
.code{margin:0;padding:16px 14px;font:400 12.5px/1.75 var(--mono);white-space:pre-wrap;overflow-wrap:anywhere;tab-size:2;counter-reset:ln}
.code code{font:inherit}
.ln{position:relative;display:inline-block;width:100%;padding-left:2.5em}
.ln::before{counter-increment:ln;content:counter(ln);position:absolute;left:0;width:1.7em;text-align:right;color:var(--dim);opacity:.65}
.window__panel:not([hidden]) .ln{animation:ln-in .5s var(--ease) backwards}
.y-key{color:#6fe9ff}.y-str{color:#ffd580}.y-num{color:#ff9d7a}.y-val{color:var(--fg)}.y-punct{color:var(--dim)}.y-com{color:var(--dim);font-style:italic}
.copy{appearance:none;display:grid;place-items:center;width:42px;height:42px;flex:none;border:1px solid var(--line2);border-radius:11px;background:none;color:var(--muted);cursor:pointer;transition:color .2s,border-color .2s}
.copy:hover{color:var(--green);border-color:var(--green)}
.copy .icon+.icon{display:none}
.copy.is-copied .icon:first-child{display:none}
.copy.is-copied .icon+.icon{display:inline-flex;color:var(--green);animation:pop .4s var(--ease)}
"##;

const PARTS: &str = r##"
/* Hero */
.hero{position:relative;display:flex;align-items:center;min-height:100vh;min-height:100svh;padding:108px 0 48px;overflow:hidden;overflow:clip}
.hero__flow{position:absolute;inset:0;width:100%;height:100%;opacity:0;transition:opacity 1.4s;-webkit-mask-image:radial-gradient(ellipse at 50% 38%,#000 15%,transparent 76%);mask-image:radial-gradient(ellipse at 50% 38%,#000 15%,transparent 76%)}
.hero__flow.is-live{opacity:.5}
.hero__grid,.phero__grid{position:absolute;inset:0;pointer-events:none;background-image:linear-gradient(var(--line) 1px,transparent 1px),linear-gradient(90deg,var(--line) 1px,transparent 1px);background-size:44px 44px;opacity:.45;-webkit-mask-image:radial-gradient(ellipse at 50% 20%,#000,transparent 72%);mask-image:radial-gradient(ellipse at 50% 20%,#000,transparent 72%);animation:grid-drift 22s linear infinite}
.hero__glow{position:absolute;left:50%;top:-18%;width:min(920px,150vw);aspect-ratio:1;pointer-events:none;background:radial-gradient(circle,rgba(0,255,157,.17),rgba(25,227,210,.06) 42%,transparent 66%);transform:translateX(-50%);animation:breathe 9s ease-in-out infinite}
.hero__in{position:relative;display:grid;gap:32px;grid-template-columns:minmax(0,1fr)}
.hero__copy{min-width:0}
.hero__badge,.hero__tag,.hero__lead,.hero__cta,.hero__visual,.stats li{animation:rise-in .9s var(--ease) backwards}
.hero__badge{animation-delay:.05s}
.hero__title{display:flex;flex-direction:column;margin-top:18px;font:700 clamp(54px,18.4vw,112px)/.9 var(--display);letter-spacing:-.045em}
.word{display:block;overflow:hidden;padding:0 0 .07em}
.ch{display:inline-block;transform:translateY(108%);animation:letter .95s var(--ease) calc(var(--i)*48ms + .12s) forwards}
.word--b .ch{color:transparent;-webkit-text-stroke:1.5px var(--fg)}
.word--c .ch{color:var(--green)}
.hero__tag{margin-top:20px;font:500 clamp(14px,4.2vw,19px)/1.4 var(--mono);color:var(--teal);animation-delay:.95s}
.hero__tag::after{content:"";display:inline-block;width:.55em;height:1.05em;margin-left:5px;vertical-align:text-bottom;background:var(--teal);animation:blink 1.1s steps(2) infinite}
.hero__lead{max-width:58ch;margin-top:16px;color:var(--muted);font-size:clamp(16px,4.2vw,18px);animation-name:slide-in;animation-delay:.25s}
.hero__cta{display:flex;flex-wrap:wrap;gap:12px;margin-top:28px;animation-delay:1.15s}
.hero__cta .btn{flex:1 1 230px}
.hero__visual{min-width:0;animation-delay:.6s;transform:translate3d(0,var(--py,0px),0)}
.hero__panel{overflow:hidden;border:1px solid var(--line2);border-radius:20px;background:rgba(9,14,17,.82);box-shadow:0 40px 90px -40px rgba(0,255,157,.4);animation:float 7s ease-in-out infinite}
.hero__dag{padding:12px 8px 14px}
.dag{display:block;width:100%;height:auto}
.dag__edge{stroke:var(--line2);stroke-width:1.4;stroke-dasharray:4 5;animation:dash 1.1s linear infinite}
.dag__packet{fill:var(--green);filter:drop-shadow(0 0 4px #00ff9d)}
.dag__node{color:var(--green)}
.dag__node rect{fill:#0b1115;stroke:currentColor;stroke-width:1.3}
.dag__node circle{fill:currentColor;animation:led 1.1s ease-in-out infinite}
.dag__node text{fill:var(--fg);font:600 11px var(--mono)}
.dag__node--c0{animation:dag-c0 6s linear infinite}
.dag__node--c1{animation:dag-c1 6s linear infinite}
.dag__node--c2{animation:dag-c2 6s linear infinite}
.dag__node--c3{animation:dag-c3 6s linear infinite}
.stats{list-style:none;margin:4px 0 0;padding:0;display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px}
.stats li{display:flex;flex-direction:column;gap:4px;min-width:0;padding:16px;border:1px solid var(--line);border-radius:14px;background:rgba(14,20,24,.66);animation-delay:calc(var(--i)*90ms + 1.25s)}
.stats strong{font:700 clamp(30px,9vw,42px)/1 var(--display);font-variant-numeric:tabular-nums}
.stats strong span+span{color:var(--green)}
.stats li>span{font:500 11.5px var(--mono);letter-spacing:.12em;text-transform:uppercase;color:var(--muted)}

/* Bands of words */
.bands{display:grid;gap:12px;padding:18px 0;overflow:hidden;border-block:1px solid var(--line);background:var(--bg2)}
.marquee{overflow:hidden;-webkit-mask-image:linear-gradient(90deg,transparent,#000 12%,#000 88%,transparent);mask-image:linear-gradient(90deg,transparent,#000 12%,#000 88%,transparent)}
.marquee__track{display:flex;width:max-content;animation:marquee 40s linear infinite}
.marquee--reverse .marquee__track{animation-direction:reverse;animation-duration:52s}
.marquee__row{display:flex;flex:none;gap:28px;margin:0;padding:0 14px;list-style:none}
.marquee__row li{display:flex;align-items:center;gap:12px;font:500 13px var(--mono);letter-spacing:.1em;text-transform:uppercase;white-space:nowrap;color:var(--muted)}
.marquee__dot{width:6px;height:6px;border-radius:1.5px;background:var(--green);transform:rotate(45deg)}
.marquee--reverse .marquee__dot{background:var(--teal)}

/* Vision */
.flowline{list-style:none;margin:0 0 28px;padding:0;display:flex;flex-wrap:wrap;gap:10px 0}
.flowline li{display:flex;align-items:center;gap:8px;padding-right:10px;font:600 13px var(--mono);color:var(--muted);animation:flow-step 7.2s infinite;animation-delay:calc(var(--i)*1.2s)}
.flowline li:not(:last-child)::after{content:"";width:18px;height:1px;background:var(--line2)}
.flowline__dot{width:9px;height:9px;border:1.5px solid currentColor;border-radius:50%}
.facts{margin:0;display:grid;grid-template-columns:minmax(0,1fr);border-top:1px solid var(--line)}
.facts__row{display:grid;grid-template-columns:minmax(0,104px) minmax(0,1fr);gap:14px;padding:14px 0;border-bottom:1px solid var(--line)}
.facts dt{padding-top:3px;font:500 11.5px var(--mono);letter-spacing:.1em;text-transform:uppercase;color:var(--dim)}
.facts dd{margin:0;font-weight:500}

/* Bricks */
.brick__icon,.module__icon{display:grid;place-items:center;width:46px;height:46px;flex:none;border:1px solid rgba(0,255,157,.22);border-radius:13px;background:rgba(0,255,157,.08);color:var(--green)}
.brick__icon{animation:bob 5s ease-in-out infinite;animation-delay:calc(var(--i)*-.9s)}

/* Engine: the live pipeline */
.engine{display:grid;gap:32px;grid-template-columns:minmax(0,1fr)}
.engine__demo,.engine__side{min-width:0}
.engine__side .checks{margin-top:0}
.sim__bar{display:flex;flex-wrap:wrap;align-items:center;gap:8px 10px;padding:12px 14px;border-bottom:1px solid var(--line);font:500 12.5px var(--mono)}
.sim__led{width:9px;height:9px;flex:none;border-radius:50%;background:var(--dim)}
.sim[data-state="running"] .sim__led{background:var(--teal);animation:beat 1s infinite}
.sim[data-state="success"] .sim__led{background:var(--green)}
.sim[data-state="failed"] .sim__led{background:var(--red)}
.sim[data-state="waiting"] .sim__led{background:var(--amber);animation:blink 1s steps(2) infinite}
.sim__branch{padding:2px 8px;border:1px solid var(--line2);border-radius:999px;color:var(--muted)}
.sim__status{color:var(--muted)}
.sim__time{margin-left:auto;color:var(--muted);font-variant-numeric:tabular-nums}
.sim__stages{display:grid;padding:14px}
.stage{position:relative;display:grid;grid-template-columns:26px minmax(0,1fr);gap:10px;padding-bottom:16px}
.stage:last-child{padding-bottom:0}
.stage__num{padding-top:14px;font:600 11px var(--mono);color:var(--dim);transition:color .3s}
.stage.is-done .stage__num{color:var(--green)}
.stage:not(:last-child)::before{content:"";position:absolute;left:7px;top:36px;bottom:2px;width:2px;border-radius:2px;background:var(--line2)}
.stage.is-done:not(:last-child)::before{background:repeating-linear-gradient(180deg,var(--green) 0 5px,transparent 5px 10px);background-size:100% 10px;animation:flow-down .6s linear infinite}
.stage__jobs{display:grid;gap:8px;grid-template-columns:minmax(0,1fr)}
.job{position:relative;display:flex;align-items:center;gap:10px;min-width:0;min-height:46px;padding:8px 12px;overflow:hidden;border:1px solid var(--line2);border-radius:12px;background:var(--panel);transition:border-color .3s,background .3s,opacity .3s}
.job__state{position:relative;width:16px;height:16px;flex:none;border:2px solid var(--dim);border-radius:50%;transition:background .3s,border-color .3s}
.job__state::after{content:"";position:absolute;left:4px;top:1px;width:4px;height:7px;border:solid #02130c;border-width:0 2px 2px 0;transform:rotate(45deg) scale(0);transition:transform .3s var(--ease)}
.job__text{display:flex;flex-direction:column;min-width:0;line-height:1.3}
.job__text strong{overflow:hidden;font:600 12.5px var(--mono);white-space:nowrap;text-overflow:ellipsis}
.job__text small{font:400 11px var(--mono);color:var(--muted)}
.job__bar{position:absolute;left:0;bottom:0;width:var(--p,0%);height:2px;background:var(--teal);transition:width .12s linear}
.job[data-status="running"]{border-color:rgba(25,227,210,.65);background:rgba(25,227,210,.06)}
.job[data-status="running"] .job__state{border-color:var(--teal);border-top-color:transparent;animation:spin .7s linear infinite}
.job[data-status="success"],.job[data-status="cached"]{border-color:rgba(0,255,157,.45)}
.job[data-status="success"] .job__state,.job[data-status="cached"] .job__state{border-color:var(--green);background:var(--green);animation:pop .45s var(--ease)}
.job[data-status="success"] .job__state::after,.job[data-status="cached"] .job__state::after{transform:rotate(45deg) scale(1)}
.job[data-status="success"] .job__bar,.job[data-status="cached"] .job__bar{background:var(--green)}
.job[data-status="cached"]{border-style:dashed}
.job[data-status="cached"] small{color:var(--teal)}
.job[data-status="failed"]{border-color:var(--red);background:rgba(255,84,104,.08);animation:shake .45s}
.job[data-status="failed"] .job__state{border-color:var(--red);background:var(--red)}
.job[data-status="failed"] .job__bar{background:var(--red)}
.job[data-status="failed"] small{color:var(--red)}
.job[data-status="skipped"]{opacity:.45;border-style:dashed}
.job[data-status="manual"]{border-color:var(--amber);background:rgba(255,194,75,.07)}
.job[data-status="manual"] .job__state{border-color:var(--amber);animation:beat-amber 1.3s infinite}
.job[data-status="manual"] small{color:var(--amber)}
.sim__controls{display:flex;flex-wrap:wrap;gap:8px;padding:0 14px 14px}
.sim__controls .btn{flex:1 1 150px}
.sim__logs{min-height:164px;margin:0;padding:12px 14px;border-top:1px solid var(--line);background:#04070a;font:400 11.5px/1.7 var(--mono)}
.sim__logs p{display:grid;grid-template-columns:40px minmax(0,1fr);gap:8px}
.sim__logs p:last-child{animation:log-in .35s var(--ease)}
.sim__logs p span:first-child{color:var(--dim);text-align:right}
.sim__logs p span:last-child{overflow-wrap:anywhere;color:var(--muted)}
.sim__logs [data-kind="ok"] span:last-child{color:var(--green)}
.sim__logs [data-kind="err"] span:last-child{color:var(--red)}
.sim__logs [data-kind="run"] span:last-child{color:var(--teal)}

/* Workflows */
.matrix{margin-top:28px;padding:18px;border:1px solid var(--line);border-radius:var(--r);background:var(--panel)}
.matrix__grid{display:grid;grid-template-columns:auto repeat(2,minmax(0,1fr));align-items:center;gap:8px;font:500 12px var(--mono)}
.matrix__head{padding:0 4px;color:var(--muted);text-align:center}
.matrix__cell{display:grid;place-items:center;height:40px;border:1px solid var(--line2);border-radius:10px;color:var(--green);animation:cell 7s infinite;animation-delay:calc(var(--i)*.45s)}
.matrix__cell .icon{width:16px;height:16px}
.matrix p{margin-top:14px;color:var(--muted);font-size:14.5px}

/* Runners */
.pool{grid-template-columns:repeat(2,minmax(0,1fr))}
.runner{padding:16px}
.runner__top{display:flex;flex-wrap:wrap;align-items:center;gap:6px 9px}
.runner__led{width:8px;height:8px;flex:none;border-radius:50%;background:var(--green);animation:beat 1.8s infinite;animation-delay:calc(var(--i)*.27s)}
.runner__arch{width:100%;font:500 11.5px var(--mono);color:var(--muted)}
.runner__meters{display:grid;gap:6px;margin:14px 0 12px}
.meter{position:relative;height:5px;overflow:hidden;border-radius:99px;background:var(--line)}
.meter i{position:absolute;inset:0;border-radius:inherit;background:var(--green);transform-origin:left;animation:load 5s ease-in-out infinite alternate;animation-delay:calc(var(--i)*-.7s)}
.meter[data-kind="ram"] i{background:var(--teal);animation-duration:7s}
.meter[data-kind="disk"] i{background:var(--blue);animation-duration:11s}
.runner__tag{font:500 11px var(--mono);letter-spacing:.1em;text-transform:uppercase;color:var(--green)}
.runner--later{border-style:dashed}
.runner--later .runner__led{background:var(--dim);animation:none}
.runner--later .meter i{opacity:.3;animation-play-state:paused}
.runner--later .runner__tag{color:var(--muted)}
.cmds{list-style:none;margin:0;padding:8px}
.cmds li{display:flex;align-items:center;gap:10px;padding:5px 5px 5px 12px;border-radius:12px;font:500 13px var(--mono);transition:background .2s}
.cmds li:hover{background:rgba(255,255,255,.03)}
.cmds code{flex:1;min-width:0;font:inherit;overflow-wrap:anywhere}
.cmds code::before{content:"$ ";color:var(--green)}

/* Sandbox */
.layers{min-width:0}
.layer{position:relative;padding:30px 9px 9px;border:1px solid rgba(0,255,157,calc(.16 + var(--i,0)*.09));border-radius:calc(22px - var(--i,0)*2px);background:rgba(0,255,157,.022);animation:layer 5s ease-in-out infinite;animation-delay:calc(var(--i)*.5s)}
.layer__label{position:absolute;top:8px;left:12px;right:10px;overflow:hidden;font:500 10.5px var(--mono);color:var(--muted);white-space:nowrap;text-overflow:ellipsis}
.layer--core{display:grid;place-items:center;padding:22px 10px;border-color:var(--teal);background:rgba(25,227,210,.08);animation:none}
.layer__job{display:inline-flex;align-items:center;gap:8px;font:600 13px var(--mono);color:var(--teal);animation:bob 3s ease-in-out infinite}

/* Cache explainer */
.explainer__list{list-style:none;margin:0;padding:10px 12px;display:grid;gap:6px}
.explainer__list li{display:grid;grid-template-columns:52px minmax(0,1fr);align-items:center;gap:3px 10px;padding:9px 10px;border-radius:10px;background:var(--panel);font:500 12.5px var(--mono);animation:explain 9s var(--ease) infinite;animation-delay:calc(var(--i)*.5s)}
.explainer__tag{padding:3px 0;border-radius:6px;font-size:11px;font-weight:700;text-align:center}
.is-hit .explainer__tag{background:var(--green);color:#02130c}
.is-miss .explainer__tag{background:var(--amber);color:#1a0d00}
.explainer__why{grid-column:2;color:var(--muted);font-weight:400;overflow-wrap:anywhere}
.explainer__gauge{height:6px;margin:4px 12px 12px;overflow:hidden;border-radius:99px;background:var(--line)}
.explainer__gauge i{display:block;width:60%;height:100%;background:var(--grad);transform-origin:left;animation:gauge 9s var(--ease) infinite}
.explainer .note{margin:0 14px 12px}

/* Security */
.scans{grid-template-columns:repeat(2,minmax(0,1fr))}
.scan{display:flex;flex-direction:column;gap:4px;min-height:118px;padding:16px}
.scan strong{font:700 17px var(--display)}
.scan>span:not([class]){color:var(--muted);font-size:13.5px;line-height:1.45}
.scan__beam{position:absolute;left:0;right:0;top:0;height:40%;border-bottom:1px solid var(--teal);background:linear-gradient(180deg,transparent,rgba(25,227,210,.16));transform:translateY(-110%);animation:beam 6.4s linear infinite;animation-delay:calc(var(--i)*.8s)}
.scan__ok{position:absolute;top:12px;right:12px;display:grid;place-items:center;width:22px;height:22px;border-radius:50%;background:rgba(0,255,157,.15);color:var(--green);animation:ok 6.4s infinite;animation-delay:calc(var(--i)*.8s)}
.scan__ok .icon{width:13px;height:13px}
.policies__list{list-style:none;margin:0;padding:0;display:grid;gap:10px;grid-template-columns:minmax(0,1fr)}
.policies__list li{display:flex;align-items:flex-start;gap:12px;padding:13px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel)}
.policies__list .icon{margin-top:2px;color:var(--amber)}

/* Signature features */
.signatures{list-style:none;margin:0;padding:0}
.signature{padding:22px}
.signature__num{display:block;font:700 46px/1 var(--display);color:transparent;-webkit-text-stroke:1px rgba(0,255,157,.5);transition:color .4s}
.signature:hover .signature__num{color:var(--green)}
.signature h3{margin:12px 0 8px;font:700 19px/1.2 var(--display)}

/* Terminal */
.term{background:#04070a}
.term__body{padding:14px 16px;font:400 12.5px/1.7 var(--mono)}
.term__body p{position:relative;overflow-wrap:anywhere}
.term__ghost{visibility:hidden}
.term__live{position:absolute;inset:0}
.term__cmd span::before{content:"❯ ";color:var(--green)}
.term__cmd{color:var(--fg)}
.term__out{color:var(--muted)}
.is-typing .term__live::after{content:"";display:inline-block;width:7px;height:1.05em;margin-left:2px;vertical-align:text-bottom;background:var(--green);animation:blink 1s steps(2) infinite}

/* Deployment */
.strategy{padding:18px}
.strategy h3{margin-bottom:6px;font:700 18px var(--display)}
.strategy__anim{display:flex;align-items:center;gap:6px;height:34px;margin-bottom:14px}
.strategy__anim span{flex:1;height:22px;border-radius:6px;background:var(--line2)}
[data-kind="rolling"] span{animation:roll 6s infinite;animation-delay:calc(var(--n)*.55s)}
[data-kind="bluegreen"] span:nth-child(-n+3){background:var(--blue);animation:env-a 5s infinite}
[data-kind="bluegreen"] span:nth-child(n+4){background:var(--green);animation:env-b 5s infinite}
[data-kind="canary"] span{background:var(--blue);animation:canary-c 7s infinite}
[data-kind="canary"] span:nth-child(1){animation-name:canary-a}
[data-kind="canary"] span:nth-child(2),[data-kind="canary"] span:nth-child(3){animation-name:canary-b}
[data-kind="recreate"] span{animation:recreate 6s infinite}
.steps{list-style:none;margin:0;padding:0;display:grid;gap:10px;grid-template-columns:minmax(0,1fr)}
.steps li{display:flex;align-items:center;gap:12px;min-width:0;padding:12px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel)}
.steps__num{display:grid;place-items:center;width:28px;height:28px;flex:none;border-radius:50%;background:var(--line2);font:700 12px var(--mono);animation:step 8.4s infinite;animation-delay:calc(var(--i)*1.2s)}

/* Roadmap */
.phases{list-style:none;margin:0;padding:0;display:grid;gap:10px;grid-template-columns:repeat(2,minmax(0,1fr))}
.phases li{display:flex;flex-direction:column;gap:6px;min-width:0;padding:14px;border:1px solid var(--line);border-radius:14px;background:var(--panel)}
.phases span{font:600 12px var(--mono);color:var(--dim)}
.phases strong{font:600 15px/1.25 var(--display);overflow-wrap:anywhere}
.phases .is-current{border-color:var(--green);box-shadow:0 0 34px -14px var(--green)}
.phases .is-current span{color:var(--green)}

/* Call to action */
.cta{position:relative;padding:96px 0;overflow:hidden;overflow:clip;text-align:center}
.cta__rings span{position:absolute;left:50%;top:50%;width:min(520px,90vw);aspect-ratio:1;border:1px solid rgba(0,255,157,.28);border-radius:50%;opacity:0;transform:translate(-50%,-50%) scale(.2);animation:ring 6s linear infinite}
.cta__rings span:nth-child(2){animation-delay:2s}
.cta__rings span:nth-child(3){animation-delay:4s}
.cta .wrap{position:relative}
.cta__title{display:flex;flex-direction:column;font:700 clamp(40px,12.4vw,92px)/.98 var(--display);letter-spacing:-.035em}
.cta .lead{margin-inline:auto}
.cta__actions{display:flex;flex-wrap:wrap;justify-content:center;gap:12px;margin-top:28px}
.cta__actions .btn{flex:1 1 240px}
"##;

const PAGES: &str = r##"
/* Inner pages */
.phero{position:relative;padding:128px 0 32px;overflow:hidden;overflow:clip}
.phero .wrap{position:relative}
.phero__title{font:700 clamp(34px,9.8vw,74px)/1.02 var(--display);letter-spacing:-.03em;text-wrap:balance}
.phero .eyebrow{animation:rise-in .8s var(--ease) backwards}
.phero__title{animation:slide-in .8s var(--ease) .08s backwards}
.phero__lead{animation:slide-in .8s var(--ease) .16s backwards}
.jump{display:flex;flex-wrap:wrap;gap:8px;margin-top:28px}
.jump a{display:inline-flex;align-items:center;gap:8px;min-height:44px;padding:8px 12px;border:1px solid var(--line2);border-radius:12px;color:var(--fg);font-size:14px;font-weight:500;text-decoration:none;transition:border-color .25s,color .25s}
.jump a:hover{border-color:var(--green);color:var(--green)}
.jump__num{font:600 11px var(--mono);color:var(--green)}
.jump small{font:500 11px var(--mono);color:var(--dim)}
.module{padding:20px}
.module__top{display:flex;align-items:center;gap:14px}
.module h3{margin:0}
.module__tag{margin:14px 0;color:var(--muted)}
.module__items{list-style:none;margin:0;padding:14px 0 0;display:grid;gap:9px;border-top:1px solid var(--line)}
.module__items li{display:flex;align-items:flex-start;gap:10px;font-size:14.5px;line-height:1.45}
.module__items .icon{width:16px;height:16px;margin-top:3px;color:var(--green)}
.module:target{border-color:var(--green);box-shadow:0 0 44px -16px var(--green)}
.arch{display:grid;max-width:860px;margin:0 auto}
.arch__layer{padding:14px;border:1px solid var(--line2);border-radius:16px;background:var(--panel)}
.arch__label{display:block;margin-bottom:10px;font:500 11px var(--mono);letter-spacing:.14em;text-transform:uppercase;color:var(--green)}
.arch__nodes{display:flex;flex-wrap:wrap;gap:8px}
.arch__node{display:inline-flex;flex:1 1 auto;align-items:center;gap:8px;min-width:0;padding:9px 12px;border:1px solid var(--line2);border-radius:11px;background:var(--bg2);font:500 12.5px var(--mono);animation:node-glow 7.2s infinite;animation-delay:calc(var(--i)*1.2s)}
.arch__node .icon{width:16px;height:16px;color:var(--teal)}
.arch__link{display:flex;justify-content:space-evenly;height:34px}
.arch__link span{width:2px;height:100%;opacity:.75;background:repeating-linear-gradient(180deg,var(--teal) 0 5px,transparent 5px 10px);background-size:100% 10px;animation:flow-down .7s linear infinite}
.stack{margin:0;display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px}
.stack__row{display:flex;flex-direction:column;gap:3px;min-width:0;padding:12px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel);transition:border-color .25s}
.stack__row:hover{border-color:var(--green)}
.stack dt{font:500 10.5px var(--mono);letter-spacing:.1em;text-transform:uppercase;color:var(--dim)}
.stack dd{margin:0;font:600 15px/1.3 var(--display);overflow-wrap:anywhere}
.modes{display:grid;gap:14px;margin-top:28px}
.modes h3{margin-top:0}
.modes p{margin-bottom:14px}
.tree__list{list-style:none;margin:0;padding:14px;display:flex;flex-wrap:wrap;gap:6px;font:400 12.5px/1.6 var(--mono)}
.tree__file,.tree__dir{flex:1 1 100%;color:var(--muted)}
.tree__dir{color:var(--fg);font-weight:600}
.tree__dir::before{content:"▸ ";color:var(--green)}
.tree__crate{padding:3px 9px;border:1px solid var(--line2);border-radius:8px;color:var(--teal);font-size:12px}
.tree.in .tree__crate{animation:pop .5s var(--ease) backwards;animation-delay:calc(var(--i)*38ms + .25s)}
.timeline{position:relative;list-style:none;margin:0;padding:0 0 0 34px;display:grid;gap:18px}
.timeline__line{position:absolute;left:8px;top:8px;bottom:8px;width:2px;overflow:hidden;border-radius:2px;background:var(--line)}
.timeline__line::after{content:"";position:absolute;inset:0;background:var(--grad);transform-origin:top;transform:scaleY(var(--track,0))}
.phase{position:relative;min-width:0}
.phase__dot{position:absolute;left:-33px;top:24px;width:16px;height:16px;border:2px solid var(--line2);border-radius:50%;background:var(--bg);transition:border-color .4s .2s,box-shadow .4s .2s}
.phase.in .phase__dot{border-color:var(--green);box-shadow:0 0 0 5px rgba(0,255,157,.13)}
.phase__card{padding:18px}
.phase__num{display:block;font:700 42px/1 var(--display);color:transparent;-webkit-text-stroke:1px rgba(0,255,157,.55)}
.phase__card h2{margin:8px 0 12px;font:700 21px/1.2 var(--display)}
.phase__now{position:absolute;top:14px;right:14px}
.phase__goal{margin:0 0 12px;color:var(--muted);font-size:14.5px;line-height:1.5}
.phase__check{margin:12px 0 0;padding-top:12px;border-top:1px solid var(--line);color:var(--muted);font-size:13.5px;line-height:1.5}
.phase:not(.is-current) .phase__now{color:var(--dim)}
.plan__title{margin:42px 0 14px;font:700 21px/1.25 var(--display)}
.plan--tests .plan__num{flex:none;min-width:84px}
.plan__note{margin:14px 0 0;color:var(--muted);font-size:14.5px;line-height:1.5}
.phase.is-current .phase__card{border-color:rgba(0,255,157,.55)}
.phase.is-current .phase__num{color:var(--green)}
.nf{position:relative;display:grid;align-items:center;min-height:100vh;min-height:100svh;padding:120px 0 64px;overflow:hidden;overflow:clip}
.nf .wrap{position:relative}
.nf__code{display:flex;margin-bottom:8px;font:700 clamp(96px,34vw,250px)/.85 var(--display);letter-spacing:-.04em;color:transparent;-webkit-text-stroke:1.5px var(--green)}
.nf__code span{animation:bob 3s ease-in-out infinite;animation-delay:calc(var(--i)*.25s)}
.nf__mark .mark{width:88px;height:88px;margin-bottom:20px}
.nf__retry{display:flex;flex:1 1 240px}
.legal .wrap{display:grid;gap:14px}
.legal .wrap>*{max-width:860px}
.legal__part{display:grid;gap:8px;min-width:0;padding:22px;border:1px solid var(--line);border-radius:var(--r);background:linear-gradient(180deg,var(--panel),var(--bg2));scroll-margin-top:90px}
.legal__part:target{border-color:rgba(0,255,157,.45)}
.legal__part h2{font:700 22px/1.2 var(--display)}
.legal__part p:last-child{color:var(--muted)}
.legal .cta__actions{justify-content:flex-start;margin-top:14px}
.nf__log{display:inline-block;min-height:0;margin-bottom:20px;border:1px solid var(--line);border-radius:10px;color:var(--red)}
.nf .cta__actions{justify-content:flex-start}

/* Footer */
.foot{position:relative;padding:56px 0 calc(28px + env(safe-area-inset-bottom));overflow:hidden;overflow:clip;border-top:1px solid var(--line);background:var(--bg2)}
.foot__glow{position:absolute;left:50%;bottom:-45%;width:min(1100px,170vw);aspect-ratio:2/1;pointer-events:none;background:radial-gradient(ellipse,rgba(0,255,157,.13),transparent 66%);transform:translateX(-50%);animation:breathe 9s ease-in-out infinite}
.foot .wrap{position:relative}
.foot__lead{display:grid;gap:28px;grid-template-columns:minmax(0,1fr)}
.foot__tag{margin:16px 0 8px;font:700 24px/1.1 var(--display);letter-spacing:-.01em}
.foot__text{max-width:54ch;margin-bottom:16px;color:var(--muted)}
.foot__app{padding:18px;border:1px solid var(--line);border-radius:var(--r);background:var(--panel)}
.foot__app h3{display:flex;align-items:center;gap:10px;margin-bottom:8px;font:600 16px var(--display)}
.foot__app h3 .icon{color:var(--green)}
.foot__app p{margin-bottom:14px;color:var(--muted);font-size:14.5px}
@media (display-mode:standalone){.foot__app{display:none}}
.foot__side{display:grid;gap:22px;min-width:0;grid-template-columns:minmax(0,1fr)}
.foot__langs h3{margin-bottom:10px;font:500 11.5px var(--mono);letter-spacing:.14em;text-transform:uppercase;color:var(--green)}
.howto{border:1px solid var(--line2);border-radius:12px;background:var(--bg);transition:border-color .25s}
.howto:hover,.howto[open]{border-color:rgba(0,255,157,.45)}
.howto summary{display:flex;align-items:center;gap:12px;min-height:48px;padding:10px 14px;border-radius:12px;font-weight:600;font-size:15px;cursor:pointer;list-style:none}
.howto summary::-webkit-details-marker{display:none}
.howto__sign{position:relative;width:12px;height:12px;flex:none;margin-left:auto;color:var(--green)}
.howto__sign::before,.howto__sign::after{content:"";position:absolute;left:0;top:5px;width:12px;height:2px;border-radius:2px;background:currentColor;transition:transform .35s var(--ease)}
.howto__sign::after{transform:rotate(90deg)}
.howto[open] .howto__sign::after{transform:none}
.howto dl{display:grid;gap:12px;margin:0;padding:2px 14px 16px;font-size:14.5px;line-height:1.45}
.howto dt{font-weight:600;color:var(--green)}
.howto dd{margin:0;color:var(--muted)}
.foot__cols{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:28px 18px;margin-top:40px;padding-top:32px;border-top:1px solid var(--line)}
.foot__col{min-width:0}
.foot__col h3{margin-bottom:10px;font:500 11.5px var(--mono);letter-spacing:.14em;text-transform:uppercase;color:var(--green)}
.foot__col ul{list-style:none;margin:0;padding:0;display:grid}
.foot__col a{display:inline-flex;align-items:center;gap:6px;min-height:40px;max-width:100%;padding:6px 0;color:var(--muted);font-size:14.5px;line-height:1.3;text-decoration:none;transition:color .2s,transform .3s var(--ease)}
.foot__col a span{min-width:0;overflow-wrap:anywhere}
.foot__col a:hover{color:var(--fg);transform:translateX(4px)}
.foot__col .icon{width:13px;height:13px;opacity:.6}
.foot__stack{display:flex;flex-wrap:wrap;align-items:center;gap:10px 14px;margin-top:32px;padding-top:24px;border-top:1px solid var(--line);font:500 12px var(--mono);color:var(--dim)}
.foot__zero{flex-basis:100%;font:400 13.5px/1.5 var(--font)}
.foot__word{display:flex;justify-content:center;margin-top:36px;font:700 clamp(72px,27vw,330px)/.8 var(--display);letter-spacing:-.05em;white-space:nowrap;user-select:none}
.foot__word span{color:transparent;-webkit-text-stroke:1px rgba(0,255,157,.28);animation:word 6s ease-in-out infinite;animation-delay:calc(var(--i)*.35s)}
.foot .foot__end{display:grid;gap:12px;margin-top:20px;font-size:13.5px;line-height:1.5;color:var(--dim)}
.foot__end::before{content:"";height:1px;margin-bottom:10px;background:var(--line)}
.foot__copy{display:grid;text-wrap:balance;align-content:center;min-height:52px;padding-right:72px;color:var(--muted)}
.foot__notice{max-width:78ch}
.foot__sign{margin-top:8px;text-wrap:balance;font:700 16px/1.35 var(--display);color:var(--fg)}
.foot__sign::before{content:"";display:block;width:44px;height:3px;margin-bottom:12px;border-radius:3px;background:var(--grad)}
.foot__up{position:absolute;right:var(--pad);top:23px;display:grid;place-items:center;width:52px;height:52px;border:1px solid var(--line2);border-radius:50%;color:var(--fg);background:var(--panel);text-decoration:none;transition:border-color .25s,color .25s}
.foot__up:hover{border-color:var(--green);color:var(--green)}
.foot__up .icon{width:20px;height:20px;animation:bob 2s ease-in-out infinite}

/* Wider screens */
@media (min-width:480px){
.stage__jobs{grid-template-columns:repeat(auto-fit,minmax(150px,1fr))}
.layer{padding:32px 14px 14px}
.runner__arch{width:auto;margin-left:auto}
}
@media (min-width:640px){
:root{--gap:28px}
.grid--2,.grid--3,.grid--4{grid-template-columns:repeat(2,minmax(0,1fr))}
.grid--bricks{grid-template-columns:repeat(6,minmax(0,1fr))}
.grid--bricks>*{grid-column:span 2}
.grid--bricks>:nth-child(n+4){grid-column:span 3}
.stats{grid-template-columns:repeat(4,minmax(0,1fr))}
.pool{grid-template-columns:repeat(3,minmax(0,1fr))}
.phases{grid-template-columns:repeat(3,minmax(0,1fr))}
.stack{grid-template-columns:repeat(3,minmax(0,1fr))}
.explainer__list li{grid-template-columns:52px minmax(0,auto) minmax(0,1fr)}
.explainer__why{grid-column:auto;text-align:right}
.hero__cta .btn,.cta__actions .btn,.more--actions .btn{flex:0 1 auto}
.sim__controls .btn{flex:0 1 auto}
}
@media (min-width:760px){
.section{padding:104px 0}
.facts{grid-template-columns:repeat(2,minmax(0,1fr));column-gap:44px}
.policies__list,.steps{grid-template-columns:repeat(2,minmax(0,1fr))}
.modes{grid-template-columns:repeat(2,minmax(0,1fr))}
.foot__lead{grid-template-columns:minmax(0,1.2fr) minmax(0,.8fr);align-items:start;gap:48px}
}
@media (min-width:960px){
.grid--3{grid-template-columns:repeat(3,minmax(0,1fr))}
.grid--4,.scans{grid-template-columns:repeat(4,minmax(0,1fr))}
.split{grid-template-columns:repeat(2,minmax(0,1fr));gap:56px}
.split--flip>:first-child{order:0}
.engine{grid-template-columns:minmax(0,1.25fr) minmax(0,.75fr);gap:48px;align-items:start}
.hero__in{grid-template-columns:minmax(0,1.05fr) minmax(0,.95fr);align-items:center;column-gap:56px}
.hero__title{font-size:clamp(84px,8.4vw,120px)}
.stats{grid-column:1/-1}
.steps{grid-template-columns:repeat(4,minmax(0,1fr))}
.phases{grid-template-columns:repeat(4,minmax(0,1fr))}
.stack{grid-template-columns:repeat(4,minmax(0,1fr))}
.modes{grid-template-columns:minmax(0,1fr)}
.timeline{padding:0;gap:6px}
.timeline__line{left:calc(50% - 1px)}
.phase{width:calc(50% - 36px)}
.phase:nth-child(odd){margin-left:auto}
.phase__dot{left:auto;right:-44px}
.phase:nth-child(odd) .phase__dot{left:-44px;right:auto}
}
@media (min-width:1180px){
.top__nav{display:flex}
.top .langs--top{display:inline-grid}
.top .top__repo{display:inline-flex}
.burger,.drawer{display:none}
.top__in{margin:12px auto 0;width:calc(100% - 32px)}
}
@media (min-width:1100px){
.grid--bricks{grid-template-columns:repeat(5,minmax(0,1fr))}
.grid--bricks>*,.grid--bricks>:nth-child(n+4){grid-column:auto}
}
"##;

const LAB: &str = r##"
/* RUNIX LAB */
.kind{display:inline-flex;align-items:center;gap:6px;padding:3px 9px;border:1px solid currentColor;border-radius:999px;background:rgba(0,255,157,.08);color:var(--green);font:600 10.5px/1.4 var(--mono);letter-spacing:.08em;text-transform:uppercase;white-space:nowrap}
.kind::before{content:"";width:6px;height:6px;flex:none;border-radius:50%;background:currentColor}
.kind[data-kind="docker"]{background:rgba(90,169,255,.1);color:var(--blue)}
.kind[data-kind="sim"]{border-style:dashed;background:rgba(180,140,255,.1);color:var(--violet)}
.kind[data-kind="sim"]::before{background:none;box-shadow:inset 0 0 0 1.5px currentColor}
.kind[data-kind="mixed"]{background:rgba(255,194,75,.1);color:var(--amber)}
.motto{display:flex;flex-wrap:wrap;gap:6px 14px;margin-top:22px;font:700 clamp(20px,6vw,30px)/1.15 var(--display);letter-spacing:-.01em}
.motto span{color:var(--dim);animation:motto 7.5s infinite;animation-delay:calc(var(--i)*1.5s)}
.callout{display:flex;align-items:flex-start;gap:12px;margin-top:24px;padding:14px 16px;border:1px solid rgba(255,194,75,.4);border-left-width:3px;border-radius:12px;background:rgba(255,194,75,.06);font-size:14.5px}
.callout .icon{margin-top:2px;color:var(--amber)}
.callout+.chips{margin-top:24px}
.note--in{margin:0 14px 12px}
.sub--first{margin-top:0}
.lead--sm{margin-top:12px;font-size:16px}
.lab{overflow:hidden;border:1px solid var(--line2);border-radius:18px;background:var(--bg2);box-shadow:0 30px 80px -44px rgba(180,140,255,.5)}
.lab .sim__led{background:var(--green);animation:beat 1.4s infinite}
.lab[data-faulty="true"] .sim__led{background:var(--red);animation:blink 1s steps(2) infinite}
.lab__sizes{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:6px;padding:12px 14px 0}
.lab__size{appearance:none;display:flex;flex-direction:column;align-items:center;gap:2px;min-width:0;min-height:48px;padding:6px 4px;border:1px solid var(--line2);border-radius:11px;background:var(--panel);color:var(--muted);cursor:pointer;transition:border-color .25s,color .25s,background .25s}
.lab__size strong{max-width:100%;overflow:hidden;font:600 12.5px var(--mono);text-overflow:ellipsis}
.lab__size small{font:500 11px var(--mono);color:var(--dim)}
.lab__size[aria-pressed="true"]{border-color:var(--green);background:rgba(0,255,157,.08);color:var(--green)}
.lab__stats{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:6px;padding:10px 14px 0}
.lab__stat{display:flex;flex-direction:column;gap:1px;min-width:0;padding:8px 10px;border-radius:10px;background:var(--panel)}
.lab__stat strong{font:700 20px/1.1 var(--display);font-variant-numeric:tabular-nums}
.lab__stat span{font:500 10px/1.3 var(--mono);letter-spacing:.05em;text-transform:uppercase;color:var(--muted);overflow-wrap:anywhere}
.lab__stat--real strong{color:var(--green)}
.lab__stat--sim strong{color:var(--violet)}
.lab__stat--err strong{color:var(--red)}
.lab__fleet{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px;padding:12px 14px 14px}
.machine{position:relative;display:flex;flex-direction:column;gap:2px;min-width:0;min-height:76px;padding:9px 10px 12px;overflow:hidden;border:1px solid var(--line2);border-radius:12px;background:var(--panel);transition:border-color .3s,background .3s;animation:pop .4s var(--ease)}
.machine__kind{align-self:flex-start;padding:1px 6px;border-radius:5px;background:var(--green);color:#02130c;font:700 9.5px/1.5 var(--mono);letter-spacing:.08em}
.machine strong{overflow:hidden;font:600 12.5px var(--mono);white-space:nowrap;text-overflow:ellipsis}
.machine small{overflow:hidden;font:400 10.5px var(--mono);color:var(--muted);white-space:nowrap;text-overflow:ellipsis}
.machine__bar{position:absolute;left:0;bottom:0;width:var(--p,0%);height:3px;background:var(--green);transition:width .12s linear}
.machine[data-real="false"]{border-style:dashed}
.machine[data-real="false"] .machine__kind{background:none;box-shadow:inset 0 0 0 1px var(--violet);color:var(--violet)}
.machine[data-real="false"] .machine__bar{background:var(--violet)}
.machine[data-state="busy"]{border-color:rgba(0,255,157,.55);background:rgba(0,255,157,.05)}
.machine[data-state="busy"][data-real="false"]{border-color:rgba(180,140,255,.65);background:rgba(180,140,255,.07)}
.machine[data-state="offline"]{border-color:var(--red);background:rgba(255,84,104,.08);animation:shake .45s}
.machine[data-state="offline"] strong{opacity:.5}
.machine[data-state="offline"] small{color:var(--red)}
.sim__logs [data-kind="sim"] span:last-child{color:var(--violet)}
.reality{margin:0;display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px}
.reality__row{display:flex;flex-direction:column;gap:8px;min-width:0;padding:12px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel)}
.reality dt{font:600 14.5px/1.3 var(--display)}
.reality dd{margin:0;display:flex;flex-direction:column;align-items:flex-start;gap:6px}
.reality small{font-size:12.5px;line-height:1.35;color:var(--muted)}
.reality .kind{max-width:100%;white-space:normal}
.mode__name{display:block;font:700 26px/1.1 var(--display);letter-spacing:.02em;color:var(--green)}
.mode[data-kind="sim"] .mode__name{color:var(--violet)}
.mode[data-kind="mixed"] .mode__name{color:var(--amber)}
.mode p{margin:6px 0 0}
.mode .chips{margin-top:14px}
.lab-modes{margin-top:24px}
.verdict{list-style:none;margin:20px 0 0;padding:0;display:grid;gap:8px}
.verdict li{display:flex;align-items:center;gap:10px;min-width:0;padding:10px 12px;border:1px solid var(--line);border-radius:12px;background:var(--panel)}
.verdict code{font:600 13px var(--mono)}
.verdict__line{flex:1;min-width:10px;height:1px;background:repeating-linear-gradient(90deg,var(--line2) 0 5px,transparent 5px 10px);background-size:10px 100%;animation:flow-right .7s linear infinite}
.images{list-style:none;margin:0;padding:0;display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px}
.images li{display:flex;flex-direction:column;gap:4px;min-width:0;padding:12px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel);transition:border-color .25s}
.images li:hover{border-color:var(--green)}
.images code{font:600 11.5px/1.4 var(--mono);color:var(--teal);overflow-wrap:anywhere}
.images strong{font:600 14.5px/1.3 var(--display);overflow-wrap:anywhere}
.images span{font-size:13px;line-height:1.4;color:var(--muted)}
.mac-modes{margin-top:24px}
.mac-modes .chips{margin-top:14px}
.fault h3{margin-top:14px}
.fault__icon{display:grid;place-items:center;width:46px;height:46px;border:1px solid rgba(255,84,104,.3);border-radius:13px;background:rgba(255,84,104,.08);color:var(--red);animation:glitch 4s infinite;animation-delay:calc(var(--i)*.6s)}
.fault ul{list-style:none;margin:12px 0 0;padding:0;display:grid;gap:6px;font-size:14px;color:var(--muted)}
.fault li::before{content:"× ";color:var(--red)}
.stats--lab{margin:0 0 20px}
.stats--lab li{animation-delay:0s}
.latency{display:grid;gap:8px;margin-bottom:18px}
.latency div{display:grid;grid-template-columns:36px minmax(0,1fr);align-items:center;gap:10px;font:500 12px var(--mono);color:var(--muted)}
.latency i{display:block;width:34%;height:8px;border-radius:99px;background:var(--green);transform-origin:left;animation:jitter 2.2s ease-in-out infinite alternate}
.latency [data-kind="p95"] i{width:68%;background:var(--teal);animation-duration:3.1s}
.latency [data-kind="p99"] i{width:94%;background:var(--amber);animation-duration:1.7s}
.profiles{grid-template-columns:repeat(2,minmax(0,1fr))}
.profile dl{display:grid;grid-template-columns:auto minmax(0,1fr);gap:2px 10px;margin:12px 0 10px;font:500 12px var(--mono)}
.profile dt{color:var(--muted)}
.profile dd{margin:0;text-align:right}
.profile__bars{display:grid;gap:5px}
.profile__bars i{display:block;width:var(--w);min-width:6%;height:5px;border-radius:99px;background:var(--green)}
.profile__bars i+i{background:var(--teal)}
.profile.in .profile__bars i{animation:grow 1.2s var(--ease) backwards}
.facts--one{grid-template-columns:minmax(0,1fr);margin-top:24px}
.plan{list-style:none;margin:0;padding:0;display:grid;grid-template-columns:minmax(0,1fr);gap:8px}
.plan li{display:flex;align-items:center;gap:12px;min-width:0;padding:11px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel)}
.plan__num{font:600 12px var(--mono);color:var(--dim)}
.plan strong{flex:1;min-width:0;font:600 14.5px/1.3 var(--display)}
@keyframes motto{0%,18%{color:#00ff9d;text-shadow:0 0 22px rgba(0,255,157,.5)}22%,100%{color:#7a8c96;text-shadow:none}}
@keyframes flow-right{to{background-position:10px 0}}
@keyframes glitch{0%,90%,100%{transform:none}92%{transform:translate(-2px,1px)}94%{transform:translate(2px,-1px)}96%{transform:translate(-1px,0)}}
@keyframes jitter{from{transform:scaleX(.8)}to{transform:scaleX(1)}}
@keyframes grow{from{width:0}}
@media (min-width:480px){
.lab__stats{grid-template-columns:repeat(5,minmax(0,1fr))}
.lab__fleet{grid-template-columns:repeat(4,minmax(0,1fr))}
}
@media (min-width:640px){
.plan{grid-template-columns:repeat(2,minmax(0,1fr))}
.images{grid-template-columns:repeat(3,minmax(0,1fr))}
.reality{grid-template-columns:repeat(3,minmax(0,1fr))}
.profiles{grid-template-columns:repeat(4,minmax(0,1fr))}
}
@media (min-width:760px){
.foot__cols{grid-template-columns:repeat(3,minmax(0,1fr))}
}
@media (min-width:960px){
.plan{grid-template-columns:repeat(3,minmax(0,1fr))}
.images,.reality{grid-template-columns:repeat(4,minmax(0,1fr))}
}
@media (min-width:1100px){
.foot__cols{grid-template-columns:repeat(6,minmax(0,1fr));column-gap:24px}
}
"##;

const APPLE: &str = r##"
/* The Apple pipeline */
.kind[data-kind="mac"]{background:rgba(255,157,92,.1);color:var(--orange)}
.apipe__steps{display:grid;grid-template-columns:minmax(0,1fr);gap:8px;padding:14px}
.apipe .job[data-real="false"]{border-style:dashed}
.apipe .job[data-real="false"][data-status="running"]{border-color:rgba(180,140,255,.7);background:rgba(180,140,255,.07)}
.apipe .job[data-real="false"][data-status="running"] .job__state{border-color:var(--violet);border-top-color:transparent}
.apipe .job[data-real="false"][data-status="success"]{border-color:rgba(180,140,255,.6)}
.apipe .job[data-real="false"][data-status="success"] .job__state{border-color:var(--violet);background:var(--violet)}
.apipe .job[data-real="false"] .job__bar{background:var(--violet)}
.apipe .job[data-real="false"] small{color:var(--violet)}
.apipe__verdict{margin:0 14px 12px;padding:10px 12px;border:1px solid var(--line2);border-radius:10px;background:var(--panel);font:500 12.5px/1.5 var(--mono);color:var(--muted);transition:color .3s,border-color .3s}
.apipe__verdict[data-result="real"]{border-color:var(--green);color:var(--green)}
.apipe__verdict[data-result="hybrid"]{border-color:var(--amber);color:var(--amber)}
.btn--mac[aria-pressed="true"]{border-color:var(--green);background:rgba(0,255,157,.1);color:var(--green)}
.fan{display:flex;flex-direction:column;align-items:center;margin-bottom:10px}
.fan--end{margin:10px 0 0}
.fan__node{max-width:100%;padding:8px 16px;border:1px solid var(--line2);border-radius:999px;background:var(--panel);font:600 12.5px var(--mono)}
.fan__link,.fan__split span{width:2px;opacity:.75;background:repeating-linear-gradient(180deg,var(--teal) 0 5px,transparent 5px 10px);background-size:100% 10px;animation:flow-down .7s linear infinite}
.fan__link{height:22px}
.fan__split{display:flex;justify-content:space-around;width:100%;max-width:820px;height:26px}
.engine3 h3{margin:14px 0 6px}
.engine3__icon{display:grid;place-items:center;width:46px;height:46px;border:1px solid rgba(0,255,157,.22);border-radius:13px;background:rgba(0,255,157,.08);color:var(--green);animation:bob 5s ease-in-out infinite;animation-delay:calc(var(--i)*-.9s)}
.engine3[data-kind="sim"] .engine3__icon{border-color:rgba(180,140,255,.3);background:rgba(180,140,255,.08);color:var(--violet)}
.engine3[data-kind="mixed"] .engine3__icon{border-color:rgba(255,194,75,.3);background:rgba(255,194,75,.08);color:var(--amber)}
.engine3[data-kind="mixed"]{border-style:dashed}
.engine3__facts{display:grid;grid-template-columns:auto minmax(0,1fr);gap:4px 12px;margin:14px 0}
.engine3__facts dt{font:500 11px/1.6 var(--mono);color:var(--muted)}
.engine3__facts dd{margin:0;font-size:13.5px;font-weight:600;text-align:right}
.audit{list-style:none;margin:0;padding:0;display:grid;grid-template-columns:minmax(0,1fr);gap:8px}
.audit li{position:relative;display:flex;align-items:flex-start;gap:10px;min-width:0;padding:11px 14px;overflow:hidden;border:1px solid var(--line);border-radius:12px;background:var(--panel);font-size:14.5px;line-height:1.4}
.audit .icon{width:16px;height:16px;margin-top:2px;color:var(--green)}
.audit__beam{position:absolute;top:0;bottom:0;left:0;width:30%;border-right:1px solid var(--teal);background:linear-gradient(90deg,transparent,rgba(25,227,210,.14));transform:translateX(-110%);animation:sweep 7s linear infinite;animation-delay:calc(var(--i)*.4s)}
.chain{list-style:none;margin:0;padding:0;display:grid;gap:8px;max-width:780px}
.chain li{display:flex;flex-wrap:wrap;align-items:center;gap:8px 12px;min-width:0;padding:11px 14px;border:1px solid var(--line);border-radius:12px;background:var(--panel)}
.chain strong{flex:1 1 150px;min-width:0;font:600 15px/1.3 var(--display)}
.chain .steps__num{display:grid;place-items:center;width:28px;height:28px;flex:none;border-radius:50%;background:var(--line2);font:700 12px var(--mono);animation:step 10.8s infinite;animation-delay:calc(var(--i)*1.2s)}
.arch__node--mac{border-style:dashed;border-color:var(--amber)}
.arch__link--right{justify-content:flex-end;padding-right:22%}
.flowline--mac{margin:0}
.arch+.split{margin-top:36px}
.promise{display:flex;flex-direction:column;margin-top:40px;font:700 clamp(24px,7.2vw,46px)/1.12 var(--display);letter-spacing:-.02em}
.promise span{color:var(--dim);animation:motto 6s infinite;animation-delay:calc(var(--i)*2s)}
.engines{margin-top:0}
@keyframes sweep{0%{transform:translateX(-110%)}12%{transform:translateX(360%)}12.01%,100%{transform:translateX(-110%)}}
@media (min-width:480px){
.apipe__steps{grid-template-columns:repeat(2,minmax(0,1fr))}
}
@media (min-width:640px){
.audit{grid-template-columns:repeat(2,minmax(0,1fr))}
}
@media (min-width:960px){
.audit{grid-template-columns:repeat(3,minmax(0,1fr))}
}
"##;

const MAC: &str = r##"
/* The Mac agent */
.kind[data-kind="native"]{background:rgba(25,227,210,.1);color:var(--teal)}
.agent__grid{display:grid;grid-template-columns:minmax(0,1fr);gap:14px;padding:14px}
.agent__grid>div{min-width:0}
.agent__label{margin:0 0 8px;font:500 10.5px var(--mono);letter-spacing:.12em;text-transform:uppercase;color:var(--dim)}
.agent__pools+.agent__label{margin-top:14px}
.probes{list-style:none;margin:0;padding:0;display:grid;gap:4px;font:500 12px/1.4 var(--mono)}
.probes li{display:flex;justify-content:space-between;gap:10px;min-width:0;padding:6px 10px;border-radius:8px;background:var(--panel);opacity:.4;transition:opacity .3s}
.probes li span:first-child{color:var(--muted)}
.probes li span:last-child{min-width:0;text-align:right;overflow-wrap:anywhere}
.probes li.is-on{opacity:1;animation:log-in .35s var(--ease)}
.probes li.is-on span:last-child{color:var(--green)}
.agent__pools li{opacity:.4;transition:opacity .3s,border-color .3s,color .3s}
.agent__pools li.is-on{opacity:1;border-color:var(--teal);color:var(--teal);animation:pop .45s var(--ease)}
.agent__job{display:grid;gap:8px}
.agent[data-phase="quarantined"]{border-color:var(--red);box-shadow:0 30px 80px -44px rgba(255,84,104,.7)}
.agent[data-phase="quarantined"] .agent__pools li{border-color:var(--red);color:var(--red);opacity:.6;text-decoration:line-through}
.btn--danger:hover{border-color:var(--red);color:var(--red)}
.arch__layer--mac{border-color:var(--teal);box-shadow:0 0 40px -18px var(--teal)}
.agent-engines{margin-top:0}
.agent-engines .chips{margin-top:14px}
.pools__text{display:flex;flex:1;flex-direction:column;gap:2px;min-width:0}
.pools code{font:600 13px var(--mono);color:var(--fg)}
.pools small{font-size:13px;color:var(--muted)}
.lead--goal{margin-top:28px;color:var(--fg)}
@media (min-width:640px){
.agent__grid{grid-template-columns:repeat(2,minmax(0,1fr))}
}
"##;

const PLANF: &str = r##"
/* The plan filter of the roadmap (radio buttons and :has, no script) */
.planf__filters{position:relative;display:flex;flex-wrap:wrap;gap:8px;margin-bottom:18px}
.planf__filters input{position:absolute;width:1px;height:1px;opacity:0;pointer-events:none}
.planf__filters label{display:inline-flex;align-items:center;gap:8px;min-height:44px;padding:8px 14px;border:1px solid var(--line2);border-radius:12px;background:var(--panel);color:var(--muted);font:600 13px var(--mono);cursor:pointer;transition:border-color .25s,color .25s,background .25s}
.planf__filters label small{padding:1px 7px;border-radius:999px;background:var(--line);color:var(--fg);font-size:11px}
.planf__filters label:hover{border-color:var(--green)}
.planf__filters input:checked+label{border-color:var(--green);background:rgba(0,255,157,.08);color:var(--green)}
.planf__filters input:checked+label[data-kind="docker"]{border-color:var(--blue);background:rgba(90,169,255,.1);color:var(--blue)}
.planf__filters input:checked+label[data-kind="sim"]{border-color:var(--violet);background:rgba(180,140,255,.1);color:var(--violet)}
.planf__filters input:checked+label[data-kind="mixed"]{border-color:var(--amber);background:rgba(255,194,75,.1);color:var(--amber)}
.planf__filters input:focus-visible+label{outline:2px solid var(--green);outline-offset:3px}
.planf .plan li{animation:log-in .45s var(--ease) backwards;animation-delay:calc(var(--i)*35ms)}
.planf:has(#pf-real:checked) .plan li:not([data-kind="real"]),
.planf:has(#pf-docker:checked) .plan li:not([data-kind="docker"]),
.planf:has(#pf-sim:checked) .plan li:not([data-kind="sim"]),
.planf:has(#pf-mixed:checked) .plan li:not([data-kind="mixed"]){display:none}
"##;

const MOTION: &str = r##"
/* Scroll reveals: hidden only once the browser bundle runs (`html.hydrated`). */
html.hydrated [data-reveal]:not(.in){opacity:0}
html.hydrated [data-reveal].in{animation:rise-in .85s var(--ease) var(--d,0ms) backwards}
html.hydrated [data-reveal="zoom"].in{animation-name:zoom-in}
html.hydrated [data-scramble]:not(.in),html.hydrated [data-count]:not(.in){opacity:1}
html.hydrated [data-scramble].in,html.hydrated [data-count].in{animation:none}
@media (min-width:960px){
html.hydrated [data-reveal="left"].in{animation-name:from-left}
html.hydrated [data-reveal="right"].in{animation-name:from-right}
}
@media (hover:hover){
.spot:hover{transform:translateY(-4px);box-shadow:0 24px 50px -30px rgba(0,255,157,.45)}
}
@keyframes rise-in{from{opacity:0;transform:translate3d(0,24px,0)}}
@keyframes slide-in{from{transform:translate3d(0,18px,0)}}
@keyframes zoom-in{from{opacity:0;transform:scale(.94)}}
@keyframes from-left{from{opacity:0;transform:translate3d(-32px,0,0)}}
@keyframes from-right{from{opacity:0;transform:translate3d(32px,0,0)}}
@keyframes letter{to{transform:none}}
@keyframes draw{to{stroke-dashoffset:0}}
@keyframes blink{50%{opacity:0}}
@keyframes spin{to{transform:rotate(360deg)}}
@keyframes pop{0%{transform:scale(.4)}60%{transform:scale(1.18)}100%{transform:scale(1)}}
@keyframes bob{50%{transform:translateY(-5px)}}
@keyframes float{50%{transform:translateY(-10px)}}
@keyframes breathe{50%{opacity:.6;transform:translateX(-50%) scale(1.08)}}
@keyframes shine{to{transform:translateX(120%)}}
@keyframes halo{0%,100%{box-shadow:0 0 0 0 rgba(0,255,157,.42)}55%{box-shadow:0 0 0 12px rgba(0,255,157,0)}}
@keyframes nudge{50%{transform:translate(var(--tx),var(--ty)) scale(1.03)}}
@keyframes beat{0%{box-shadow:0 0 0 0 rgba(0,255,157,.6)}70%,100%{box-shadow:0 0 0 8px rgba(0,255,157,0)}}
@keyframes beat-amber{0%{box-shadow:0 0 0 0 rgba(255,194,75,.6)}70%,100%{box-shadow:0 0 0 8px rgba(255,194,75,0)}}
@keyframes led{50%{opacity:.45}}
@keyframes shake{20%{transform:translateX(-5px)}40%{transform:translateX(5px)}60%{transform:translateX(-3px)}80%{transform:translateX(3px)}}
@keyframes grid-drift{to{background-position:44px 44px,44px 44px}}
@keyframes dash{to{stroke-dashoffset:-18}}
@keyframes dag-c0{0%{color:#19e3d2}6%,97%{color:#00ff9d}100%{color:#3b4b55}}
@keyframes dag-c1{0%,17%{color:#3b4b55}18%,39%{color:#19e3d2}40%,97%{color:#00ff9d}100%{color:#3b4b55}}
@keyframes dag-c2{0%,51%{color:#3b4b55}52%,69%{color:#19e3d2}70%,97%{color:#00ff9d}100%{color:#3b4b55}}
@keyframes dag-c3{0%,79%{color:#3b4b55}80%,89%{color:#19e3d2}90%,97%{color:#00ff9d}100%{color:#3b4b55}}
@keyframes marquee{to{transform:translateX(-50%)}}
@keyframes flow-step{0%,15%{color:#00ff9d;text-shadow:0 0 16px rgba(0,255,157,.6)}18%,100%{color:#93a4ae;text-shadow:none}}
@keyframes flow-down{to{background-position:0 10px}}
@keyframes log-in{from{opacity:0;transform:translateY(6px)}}
@keyframes ln-in{from{opacity:0;transform:translateX(-10px)}}
@keyframes wave{0%,12%{border-color:#00ff9d;color:#00ff9d;box-shadow:0 0 20px -6px #00ff9d}24%,100%{border-color:#27353e;color:#e8f1f2;box-shadow:none}}
@keyframes cell{0%,8%{border-color:#27353e;background:transparent;color:transparent}11%,30%{border-color:#19e3d2;background:rgba(25,227,210,.1);color:transparent}34%,92%{border-color:rgba(0,255,157,.55);background:rgba(0,255,157,.1);color:#00ff9d}100%{border-color:#27353e;background:transparent;color:transparent}}
@keyframes load{0%{transform:scaleX(.18)}35%{transform:scaleX(.72)}60%{transform:scaleX(.4)}100%{transform:scaleX(.9)}}
@keyframes layer{0%,100%{box-shadow:inset 0 0 0 0 rgba(0,255,157,0)}10%{box-shadow:inset 0 0 24px 0 rgba(0,255,157,.24)}30%{box-shadow:inset 0 0 0 0 rgba(0,255,157,0)}}
@keyframes explain{0%{opacity:0;transform:translateX(-12px)}6%,88%{opacity:1;transform:none}96%,100%{opacity:0;transform:none}}
@keyframes gauge{0%{transform:scaleX(0)}40%,88%{transform:scaleX(1)}100%{transform:scaleX(0)}}
@keyframes beam{0%{transform:translateY(-110%)}14%{transform:translateY(260%)}14.01%,100%{transform:translateY(-110%)}}
@keyframes ok{0%,13%{transform:scale(0)}17%{transform:scale(1.25)}20%,94%{transform:scale(1)}100%{transform:scale(0)}}
@keyframes roll{0%,6%{background:#5aa9ff}14%,84%{background:#00ff9d}96%,100%{background:#5aa9ff}}
@keyframes env-a{0%,44%{opacity:1}54%,94%{opacity:.18}100%{opacity:1}}
@keyframes env-b{0%,44%{opacity:.18}54%,94%{opacity:1}100%{opacity:.18}}
@keyframes canary-a{0%,8%{background:#5aa9ff}14%,90%{background:#00ff9d}100%{background:#5aa9ff}}
@keyframes canary-b{0%,38%{background:#5aa9ff}44%,90%{background:#00ff9d}100%{background:#5aa9ff}}
@keyframes canary-c{0%,66%{background:#5aa9ff}72%,90%{background:#00ff9d}100%{background:#5aa9ff}}
@keyframes recreate{0%,18%{background:#5aa9ff;transform:none}28%,48%{background:#27353e;transform:scaleY(.25)}60%,92%{background:#00ff9d;transform:none}100%{background:#5aa9ff;transform:none}}
@keyframes step{0%,13%{background:#00ff9d;color:#02130c;box-shadow:0 0 0 6px rgba(0,255,157,.16)}16%,100%{background:#27353e;color:#e8f1f2;box-shadow:none}}
@keyframes ring{0%{opacity:.9;transform:translate(-50%,-50%) scale(.2)}100%{opacity:0;transform:translate(-50%,-50%) scale(2.2)}}
@keyframes node-glow{0%,14%{border-color:#00ff9d;box-shadow:0 0 22px -8px #00ff9d}18%,100%{border-color:#27353e;box-shadow:none}}
@keyframes word{0%,100%{-webkit-text-stroke-color:rgba(0,255,157,.25);text-shadow:none}12%{-webkit-text-stroke-color:#00ff9d;text-shadow:0 0 44px rgba(0,255,157,.5)}30%{-webkit-text-stroke-color:rgba(0,255,157,.25);text-shadow:none}}
@media (prefers-reduced-motion:reduce){
*,*::before,*::after{animation-duration:.01ms!important;animation-delay:0ms!important;animation-iteration-count:1!important;transition-duration:.01ms!important;scroll-behavior:auto!important}
.dag__packet{display:none}
.hero__flow{display:none}
}
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braces_are_balanced() {
        let css = css();
        assert_eq!(css.matches('{').count(), css.matches('}').count());
        assert!(css.len() > 20_000);
    }

    /// Every animation that is used is defined, and the other way round.
    #[test]
    fn keyframes_match_their_uses() {
        let css = css();
        let defined: Vec<&str> = css
            .split("@keyframes ")
            .skip(1)
            .filter_map(|rest| rest.split('{').next())
            .collect();
        for name in &defined {
            let used = [
                format!("animation:{name} "),
                format!("animation-name:{name}}}"),
                format!("animation-name:{name};"),
            ];
            assert!(used.iter().any(|u| css.contains(u)), "{name} is never used");
        }
        for rule in css.split("animation:").skip(1) {
            let name = rule.split([' ', ';', '}']).next().unwrap_or("");
            if matches!(name, "none" | "inherit") {
                continue;
            }
            assert!(defined.contains(&name), "@keyframes {name} is missing");
        }
    }

    /// The colour of a custom property of `:root`, as red, green and blue.
    fn color(name: &str) -> [f64; 3] {
        let css = css();
        let start = css.find(&format!("--{name}:#")).expect(name) + name.len() + 4;
        let hex = &css[start..start + 6];
        [0, 2, 4].map(|i| f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.0)
    }

    /// The contrast ratio of two colours (WCAG 2).
    fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
        let luminance = |c: [f64; 3]| {
            let f = |v: f64| {
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
        };
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Every text colour stays readable (WCAG AA, 4.5:1) on every background.
    #[test]
    fn text_colours_have_enough_contrast() {
        for text in [
            "fg", "muted", "dim", "green", "teal", "amber", "red", "violet",
        ] {
            for background in ["bg", "bg2", "panel"] {
                let ratio = contrast(color(text), color(background));
                assert!(ratio >= 4.5, "--{text} on --{background}: {ratio:.2}");
            }
        }
    }

    /// Fixed widths wider than a small phone would push the page sideways.
    #[test]
    fn nothing_has_a_fixed_width_wider_than_a_phone() {
        let css = css();
        for rule in css.split([';', '{']) {
            let Some(value) = rule
                .strip_prefix("width:")
                .or_else(|| rule.strip_prefix("min-width:"))
            else {
                continue;
            };
            if let Some(px) = value.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()) {
                assert!(px <= 280.0, "{rule}");
            }
        }
    }
}
