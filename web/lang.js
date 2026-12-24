// The page's language: English, or Brazilian Portuguese when the browser (or
// the visitor, with the link at the bottom) prefers it. index.html is written
// in English; `translatePage` puts the Portuguese over it.

const saved = localStorage.getItem("shoulder-lang");
const pt = saved ? saved === "pt" : /^pt\b/i.test(navigator.language || "");

/// A text in the page's language.
export const tr = (en, br) => (pt ? br : en);

/// What the elements marked `data-t` say (HTML: the texts are all ours).
const TEXTS = {
  headline: `Assista aos amigos <span>jogando</span>`,
  tagline: `Compartilhamento de tela nativo para jogar com os amigos: captura na GPU, AV1/HEVC/H.264, som e
    câmera, com criptografia de ponta a ponta quando há senha. Os amigos digitam seu nome e já estão assistindo.`,
  getApp: `Baixar o app`,
  needServer: `Para transmitir pela internet, você também precisa de <a href="#server">um servidor</a>.
    Vai assistir a um amigo? Ele já tem um.`,
  watch: `Assistir`,
  step1: `Configure um servidor`,
  step1p: `Uma vez só, por um de vocês. Ele repassa a transmissão para todo mundo. <a href="#server">Como ter um</a>`,
  step2: `Entre ao vivo`,
  step2p: `Escolha uma tela ou janela no app. A codificação é na GPU, então seu jogo não perde quadros.`,
  step3: `Envie um link`,
  step3p: `Copie o link no app e envie aos amigos, por onde vocês conversam.`,
  step4: `Eles assistem`,
  step4p: `No app, com a imagem mais fluida, ou aqui mesmo no Chrome ou Edge, sem instalar nada.`,
  ownServer: `Tenha seu próprio servidor`,
  ownServerP: `Não existe um servidor público do shoulder: você hospeda um, e seus amigos o compartilham. Você envia
    sua transmissão uma vez, e o servidor a copia para todos que assistem.`,
  needLinux: `<b>Uma máquina Linux com IP público.</b> Uma VPS pequena basta: 1 vCPU, 512 MB de memória.`,
  needPort: `<b>Porta UDP 4433 aberta</b> no firewall, e no painel do provedor, se ele tiver um.`,
  needUpload: `<b>Upload para cada espectador.</b> 10 Mbps para 4 amigos são 40 Mbps, cerca de 18 GB por hora.`,
  needDomain: `Ter um domínio é opcional, e não há certificado para configurar.`,
  composeP: `Precisa do Git e do Docker com Compose. Ele compila o servidor a partir do código, então a primeira vez demora.`,
  dockerP: `O mesmo servidor, sem o Compose. Mantenha o volume <code>/data</code>: ele guarda o certificado do servidor.`,
  fileTitle: `Baixar o servidor <span>· um arquivo, sem Docker</span>`,
  fileP: `<a href="https://github.com/vensauro/shoulder/releases/latest/download/shoulder-server-linux-x86_64">shoulder-server-linux-x86_64</a>
    roda em qualquer Linux x86-64.`,
  fileKeep: `Ele roda até você fechar o terminal. Para mantê-lo rodando e iniciar junto com a máquina, use o
    <a href="https://github.com/vensauro/shoulder/blob/main/deploy/shoulder-relay.service">serviço do systemd</a>.`,
  thenApp: `<b>Depois, no app:</b> abra Configurações e digite o endereço e a senha do servidor. A senha é só para quem
    transmite. Quem só assiste nunca precisa dela.`,
  otherWays: `Vai usar Dokploy, um servidor em casa ou seu próprio PC? Veja o
    <a href="https://github.com/vensauro/shoulder/blob/main/docs/server.md">guia completo do servidor</a> (em inglês).`,
  footer: `Gratuito e de código aberto ·
    <a href="https://github.com/vensauro/shoulder">GitHub</a> ·
    <a href="https://github.com/vensauro/shoulder/releases">Todas as versões</a>`,
  watchWho: `Assistir <span id="host"></span>`,
  yourNick: `Seu nome (quem transmite vê)`,
  streamPassword: `Senha da transmissão`,
  watchHere: `Assistir aqui`,
  openApp: `Abrir no app`,
  hint: `Tem o app do shoulder? "Abrir no app" mostra a transmissão lá, mais fluida.`,
  back: `Voltar`,
  live: `AO VIVO`,
  watching: `Assistindo <b id="bar-host"></b>`,
  mute: `Silenciar`,
  hideCamera: `Esconder câmera`,
  zoom: `Zoom`,
  stats: `Estatísticas`,
  fullscreen: `Tela cheia`,
};

/// Attributes, by element id.
const ATTRS = {
  "paste-link": { placeholder: "Recebeu um link? Cole aqui", "aria-label": "Link da transmissão" },
  me: { placeholder: "opcional" },
  cam: { title: "Clique: mover · C: esconder" },
  zoom: { title: "Ctrl+rolagem, + / − ou pinça; arraste para mover; 0: imagem inteira" },
  full: { title: "F ou clique duplo" },
};

/// Puts the page in its language, and sets up the links that change it. Call
/// it before touching the page: it replaces what's inside the marked elements.
export function translatePage() {
  if (pt) {
    document.documentElement.lang = "pt-BR";
    document.title = "shoulder: assista aos amigos jogando";
    for (const el of document.querySelectorAll("[data-t]")) el.innerHTML = TEXTS[el.dataset.t];
    for (const [id, attrs] of Object.entries(ATTRS)) {
      for (const [k, v] of Object.entries(attrs)) document.getElementById(id).setAttribute(k, v);
    }
  }
  for (const b of document.querySelectorAll(".lang")) {
    b.textContent = pt ? "English" : "Português (Brasil)";
    b.lang = pt ? "en" : "pt-BR";
    b.addEventListener("click", () => {
      localStorage.setItem("shoulder-lang", pt ? "en" : "pt");
      location.reload();
    });
  }
}
