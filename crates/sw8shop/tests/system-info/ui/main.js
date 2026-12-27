// The client binds runAction to the project and addon that opened this panel.
function mount(root, { runAction }) {
  const section = document.createElement("section");
  section.style.cssText = "display:grid; gap:12px; padding:20px; font:14px system-ui";

  const heading = document.createElement("h2");
  heading.style.margin = "0";
  heading.textContent = "Project computer";

  const result = document.createElement("output");
  result.style.cssText = "font:14px ui-monospace, monospace; overflow-wrap:anywhere";
  result.textContent = "Check the operating system and processor architecture.";

  const button = document.createElement("button");
  button.style.cssText = "justify-self:start; padding:6px 12px; font:inherit";
  button.textContent = "Show system info";
  button.onclick = async () => {
    button.disabled = true;
    result.textContent = "Checking…";
    try {
      const output = await runAction("platform");
      result.textContent = output.trim() || "No system information returned.";
      button.textContent = "Refresh";
    } catch (error) {
      result.textContent = error.message || "Could not reach the project computer.";
      button.textContent = "Try again";
    } finally {
      button.disabled = false;
    }
  };

  section.append(heading, result, button);
  root.replaceChildren(section);
}
