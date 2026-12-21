const messages = document.getElementById("messages");
const form = document.getElementById("composer");
const input = document.getElementById("message-input");

form.addEventListener("submit", (event) => {
  event.preventDefault();
  const text = input.value.trim();
  if (!text) return;
  const bubble = document.createElement("div");
  bubble.className = "bubble mine";
  bubble.textContent = text;
  messages.appendChild(bubble);
  input.value = "";
  input.focus();
  messages.scrollTop = messages.scrollHeight;
});
