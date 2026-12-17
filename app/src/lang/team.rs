//! Words for High trust agentic: the setting that lets an agent a person
//! talks to start a team of other agents, and the banner that says one
//! did.
//!
//! Written in-house with the rest of the table's conventions: keycaps, `ssh`,
//! file names and product names stay as they are, and every `{placeholder}`
//! survives. English is the source of truth.

pub struct Team {
    /// Settings row title: the switch that lets an agent start other agents. A name; keep it short.
    pub st_title: &'static str,
    /// Under it: what switching it on allows, and the one limit.
    pub st_sub: &'static str,
    /// The banner when an agent starts a team. {who} is the coordinator's pane name, {team} the team's name, {count} how many agents.
    pub started: &'static str,
    /// Row in a seat's right-click menu on the Threshing Floor: promote this pane so its agent may start other agents. A filled or hollow dot is drawn before it.
    pub orch_row: &'static str,
    /// Appended to that row while the window's High trust agentic switch is off, so the promotion does nothing yet.
    pub orch_needs_switch: &'static str,
    /// Settings row title: the switch that lets the page reader Artifactory type the person's own notes into an agent. Artifactory is a product name.
    pub reader_title: &'static str,
    /// Under it: what pressing Enter there does, that it waits, and what off means.
    pub reader_sub: &'static str,
}

pub const EN: Team = Team {
    st_title: "High trust agentic",
    st_sub: "An agent you promote to orchestrator may open a tab, start other agents in it and prompt them. Promote a pane from its card on the Threshing Floor. Off: only you start agents.",
    started: "{who} started a team: {team} · {count} agents",
    orch_row: "Orchestrator: may start agents",
    orch_needs_switch: "needs High trust agentic",
    reader_title: "Notes from Artifactory",
    reader_sub: "When you press Enter on a page in Artifactory, type your notes into the agent that made it and send them. It waits until that agent is at rest. Off: Artifactory types nothing here.",
};

pub const ES: Team = Team {
    st_title: "Agentes de alta confianza",
    st_sub: "Un agente que promuevas a orquestador puede abrir una pestaña, iniciar otros agentes en ella y darles indicaciones. Promueve un panel desde su tarjeta en el Threshing Floor. Apagado: solo tú inicias agentes.",
    started: "{who} inició un equipo: {team} · {count} agentes",
    orch_row: "Orquestador: puede iniciar agentes",
    orch_needs_switch: "requiere Agentes de alta confianza",
    reader_title: "Notas de Artifactory",
    reader_sub: "Cuando pulsas Intro en una página de Artifactory, escribe tus notas en el agente que la hizo y las envía. Espera a que ese agente esté en reposo. Apagado: Artifactory no escribe nada aquí.",
};

pub const DE: Team = Team {
    st_title: "Agenten mit hohem Vertrauen",
    st_sub: "Ein Agent, den du zum Orchestrator beförderst, darf einen Tab öffnen, darin weitere Agenten starten und sie beauftragen. Befördere einen Bereich über seine Karte im Threshing Floor. Aus: nur du startest Agenten.",
    started: "{who} hat ein Team gestartet: {team} · {count} Agenten",
    orch_row: "Orchestrator: darf Agenten starten",
    orch_needs_switch: "braucht Agenten mit hohem Vertrauen",
    reader_title: "Notizen aus Artifactory",
    reader_sub: "Wenn du auf einer Seite in Artifactory Enter drückst, werden deine Notizen in den Agenten getippt, der sie erstellt hat, und abgeschickt. Es wartet, bis dieser Agent ruht. Aus: Artifactory tippt hier nichts.",
};

pub const FR: Team = Team {
    st_title: "Agents à haute confiance",
    st_sub: "Un agent que vous promouvez orchestrateur peut ouvrir un onglet, y démarrer d'autres agents et leur donner des instructions. Promouvez un panneau depuis sa carte sur le Threshing Floor. Désactivé : vous seul démarrez des agents.",
    started: "{who} a démarré une équipe : {team} · {count} agents",
    orch_row: "Orchestrateur : peut démarrer des agents",
    orch_needs_switch: "nécessite Agents à haute confiance",
    reader_title: "Notes depuis Artifactory",
    reader_sub: "Quand vous appuyez sur Entrée sur une page dans Artifactory, vos notes sont saisies dans l'agent qui l'a faite, puis envoyées. Cela attend que cet agent soit au repos. Désactivé : Artifactory n'écrit rien ici.",
};

pub const RU: Team = Team {
    st_title: "Агенты с высоким доверием",
    st_sub: "Агент, которого вы назначили оркестратором, может открыть вкладку, запустить в ней других агентов и давать им поручения. Назначьте панель через её карточку на Threshing Floor. Выключено: агентов запускаете только вы.",
    started: "{who} запустил команду: {team} · агентов: {count}",
    orch_row: "Оркестратор: может запускать агентов",
    orch_needs_switch: "нужен режим «Агенты с высоким доверием»",
    reader_title: "Заметки из Artifactory",
    reader_sub: "Когда вы нажимаете Enter на странице в Artifactory, ваши заметки вводятся агенту, который её сделал, и отправляются. Ввод ждёт, пока агент освободится. Выключено: Artifactory здесь ничего не вводит.",
};

pub const ZH: Team = Team {
    st_title: "高信任代理模式",
    st_sub: "你提升为编排者的代理可以打开标签页、在其中启动其他代理并向它们下达指令。在 Threshing Floor 上通过窗格的卡片进行提升。关闭时：只有你能启动代理。",
    started: "{who} 启动了团队：{team} · {count} 个代理",
    orch_row: "编排者：可以启动代理",
    orch_needs_switch: "需要开启高信任代理模式",
    reader_title: "来自 Artifactory 的笔记",
    reader_sub: "你在 Artifactory 的页面上按 Enter 时，把你的笔记输入到制作该页面的代理并发送。会等到该代理空闲。关闭时：Artifactory 不会在这里输入任何内容。",
};

pub const JA: Team = Team {
    st_title: "高信頼エージェント",
    st_sub: "オーケストレーターに昇格させたエージェントは、タブを開き、そこで別のエージェントを起動して指示できます。昇格は Threshing Floor のカードから行います。オフ: エージェントを起動するのはあなただけです。",
    started: "{who} がチームを開始: {team} · エージェント {count}",
    orch_row: "オーケストレーター: エージェントを起動できる",
    orch_needs_switch: "高信頼エージェントが必要",
    reader_title: "Artifactory からのメモ",
    reader_sub: "Artifactory のページで Enter を押すと、そのページを作ったエージェントにメモを入力して送信します。エージェントの手が空くまで待ちます。オフ: Artifactory はここに何も入力しません。",
};

pub const KO: Team = Team {
    st_title: "고신뢰 에이전트",
    st_sub: "오케스트레이터로 승격한 에이전트는 탭을 열고 그 안에서 다른 에이전트를 시작해 지시할 수 있습니다. Threshing Floor의 카드에서 창을 승격하세요. 끔: 에이전트는 사용자만 시작합니다.",
    started: "{who}이(가) 팀을 시작함: {team} · 에이전트 {count}",
    orch_row: "오케스트레이터: 에이전트를 시작할 수 있음",
    orch_needs_switch: "고신뢰 에이전트 필요",
    reader_title: "Artifactory의 메모",
    reader_sub: "Artifactory 페이지에서 Enter를 누르면 그 페이지를 만든 에이전트에 메모를 입력하고 보냅니다. 에이전트가 쉴 때까지 기다립니다. 끔: Artifactory는 여기에 아무것도 입력하지 않습니다.",
};

pub const HI: Team = Team {
    st_title: "उच्च भरोसे वाले एजेंट",
    st_sub: "जिस एजेंट को आप ऑर्केस्ट्रेटर बनाते हैं वह एक टैब खोल सकता है, उसमें दूसरे एजेंट शुरू कर सकता है और उन्हें निर्देश दे सकता है। Threshing Floor पर पैन के कार्ड से उसे ऑर्केस्ट्रेटर बनाएँ। बंद: एजेंट केवल आप शुरू करते हैं।",
    started: "{who} ने टीम शुरू की: {team} · {count} एजेंट",
    orch_row: "ऑर्केस्ट्रेटर: एजेंट शुरू कर सकता है",
    orch_needs_switch: "उच्च भरोसे वाले एजेंट चालू होना चाहिए",
    reader_title: "Artifactory से नोट्स",
    reader_sub: "जब आप Artifactory में किसी पेज पर Enter दबाते हैं, तो आपके नोट्स उसे बनाने वाले एजेंट में टाइप करके भेजे जाते हैं। यह एजेंट के खाली होने तक रुकता है। बंद: Artifactory यहाँ कुछ भी टाइप नहीं करता।",
};
