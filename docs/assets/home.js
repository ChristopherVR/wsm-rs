const hero = document.querySelector(".hero");
const sky = hero.querySelector(".sky");
const motion = hero.querySelector(".motion");
const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");

function setPaused(paused) {
  hero.classList.toggle("paused", paused);
  const label = paused ? "Play animations" : "Pause animations";
  motion.setAttribute("aria-label", label);
  motion.title = label;
}

function addLights(kind, count, top, range) {
  for (let i = 0; i < count; i++) {
    const light = document.createElement("i");
    light.className = kind;
    light.style.left = Math.random() * 100 + "%";
    light.style.top = top + Math.random() * range + "%";
    light.style.animationDelay = -Math.random() * 8 + "s";
    sky.append(light);
  }
}

addLights("star", 32, 2, 43);
addLights("firefly", 24, 82, 18);
setPaused(reducedMotion.matches);
hero.classList.add("animated");
motion.hidden = false;
motion.addEventListener("click", () => setPaused(!hero.classList.contains("paused")));
reducedMotion.addEventListener("change", () => setPaused(reducedMotion.matches));

const menu = hero.querySelector(".menu");
const links = hero.querySelector(".links");
function showMenu(open) {
  menu.setAttribute("aria-expanded", String(open));
  links.classList.toggle("open", open);
}

menu.hidden = false;
menu.closest("nav").classList.add("interactive");
menu.addEventListener("click", () => showMenu(!links.classList.contains("open")));
document.addEventListener("click", event => {
  if (!menu.contains(event.target)) showMenu(false);
});
document.addEventListener("focusin", event => {
  if (event.target !== menu && !links.contains(event.target)) showMenu(false);
});
document.addEventListener("keydown", event => {
  if (event.key === "Escape" && links.classList.contains("open")) {
    showMenu(false);
    menu.focus();
  }
});

const playlist = document.querySelector(".playlist");
const video = document.querySelector("video");
function playDemo(link) {
  playlist.querySelector("[aria-current]").removeAttribute("aria-current");
  link.setAttribute("aria-current", "true");
  video.setAttribute("aria-label", link.textContent);
  if (video.src !== link.href) {
    video.removeAttribute("poster");
    video.src = link.href;
  }
  // Native controls remain available if the browser blocks playback.
  video.play().catch(() => {});
}

if (video.canPlayType("video/mp4")) {
  playlist.addEventListener("click", event => {
    const link = event.target.closest("a");
    if (!link || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    playDemo(link);
  });
  hero.querySelector(".watch").addEventListener("click", () => {
    playDemo(playlist.querySelector("[aria-current]"));
  });
} else {
  video.hidden = true;
}
