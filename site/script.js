// Copy buttons for the commands. Without JavaScript they stay hidden.
if (navigator.clipboard) {
  document.querySelectorAll(".code").forEach(function (block) {
    var button = block.querySelector(".copy");
    var code = block.querySelector("code");
    button.hidden = false;
    button.setAttribute("aria-label", "Copy: " + code.textContent.split("\n")[0]);
    button.addEventListener("click", function () {
      navigator.clipboard.writeText(code.textContent).then(function () {
        button.textContent = "Copied";
        setTimeout(function () { button.textContent = "Copy"; }, 1600);
      });
    });
  });
}

// The explainer: YouTube's player loads only after a click, so the page asks nothing of Google
// before. Without JavaScript the link opens the video on YouTube.
var facade = document.querySelector(".yt-facade");
if (facade) {
  facade.addEventListener("click", function (event) {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    var frame = document.createElement("iframe");
    frame.className = "demo-frame";
    frame.title = "Robosled explainer on YouTube";
    frame.allow = "autoplay; encrypted-media; picture-in-picture; fullscreen";
    // The site sends no referrer, but YouTube's player refuses to play without one.
    frame.referrerPolicy = "strict-origin-when-cross-origin";
    frame.src = facade.dataset.embed;
    facade.replaceWith(frame);
    frame.focus();
  });
}
