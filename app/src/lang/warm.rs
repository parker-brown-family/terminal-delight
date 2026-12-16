//! Words for the cache clock and keep warm: the chip on an agent pane's header
//! that says whether its conversation is still cached, and the menu that keeps
//! it so while its person is away.
//!
//! Written in-house with the rest of the table's conventions. `Ŧ` is the token
//! symbol (Parker, 2026-12-04) and is never translated; sizes and spans arrive
//! already formatted (`Ŧ250k`, `7h52m`). Every `{placeholder}` survives.
//! English is the source of truth.

pub struct Warm {
    /// Menu row before keep warm is on; one click opens the lengths. A hollow dot is drawn before it.
    pub row: &'static str,
    /// The same row once the lengths are open, above the 2 h … 24 h chips.
    pub row_for: &'static str,
    /// The row while it runs. {left} is the time left, like 7h52m. A filled dot is drawn before it.
    pub row_on: &'static str,
    /// The row that switches it off.
    pub stop: &'static str,
    /// One word on the header chip of a pane whose cache has expired, before its size.
    pub chip_cold: &'static str,
    /// Cache detail: still cached. {left} is how long until it expires.
    pub warm: &'static str,
    /// Cache detail: expired. {time} is the local time it expired, HH:MM.
    pub cold: &'static str,
    /// Cache detail: nothing could be read about the cache yet.
    pub unmeasured: &'static str,
    /// Cache detail: how big the conversation is. {tokens} is like Ŧ250k.
    pub holds: &'static str,
    /// Cache detail: what a message sent after it expires writes again. {tokens} is like Ŧ250k.
    pub wake: &'static str,
    /// Cache detail: the cache lives an hour after each message.
    pub life_hour: &'static str,
    /// Cache detail: the cache lives five minutes (the account is past its plan's usage).
    pub life_five: &'static str,
    /// Keep warm detail: pings so far that were proved to find the cache still warm. {n} is the count, {time} the last one, HH:MM.
    pub proved: &'static str,
    /// Keep warm detail: switched on while already expired; it starts with the next message.
    pub armed: &'static str,
    /// Why it cannot be switched on: not a Claude Code pane.
    pub no_claude: &'static str,
    /// Why it cannot be switched on: the agent is asleep.
    pub no_asleep: &'static str,
    /// Why it cannot be switched on: the pane is marked read-only or off-limits to agents.
    pub no_closed: &'static str,
    /// Why it cannot be switched on: no cache reading yet.
    pub no_reading: &'static str,
    /// Why it cannot be switched on: the cache lives five minutes.
    pub no_five: &'static str,
    /// It stopped: the hours ran out. {hours} is the number chosen.
    pub stop_expired: &'static str,
    /// It stopped: a ping found the cache already expired. {time} is HH:MM.
    pub stop_cold: &'static str,
    /// It stopped: no ping could be typed in time. {time} is when it expired, {why} what the agent was doing.
    pub stop_missed: &'static str,
    /// It stopped: a ping was typed and did not finish. {why} is the reason.
    pub stop_failed: &'static str,
    /// It stopped: the cache dropped to five minutes.
    pub stop_five: &'static str,
    /// It stopped: the pane was closed to agents' writes.
    pub stop_closed: &'static str,
    /// It stopped: the agent left the pane.
    pub stop_gone: &'static str,
    /// It stopped: a ping's message never showed up in the conversation.
    pub stop_no_proof: &'static str,
}

pub const EN: Warm = Warm {
    row: "Keep warm…",
    row_for: "Keep warm for",
    row_on: "Keep warm · {left} left",
    stop: "Stop keeping warm",
    chip_cold: "cold",
    warm: "cached · cold in {left}",
    cold: "cold since {time}",
    unmeasured: "cache unmeasured",
    holds: "holds {tokens}",
    wake: "a message now writes {tokens} again",
    life_hour: "1-hour cache",
    life_five: "5-minute cache (usage overage)",
    proved: "{n} pings proved warm · last {time}",
    armed: "cold now: keeping warm starts with the next message",
    no_claude: "Claude Code panes only",
    no_asleep: "asleep: it wakes cold",
    no_closed: "closed to agents: open it to keep it warm",
    no_reading: "no cache reading yet",
    no_five: "5-minute cache: it would ping every 4 minutes",
    stop_expired: "stopped: {hours} h are up",
    stop_cold: "stopped: the cache was already cold at {time}",
    stop_missed: "stopped: could not ping before {time} ({why})",
    stop_failed: "stopped: a ping failed ({why})",
    stop_five: "stopped: the cache dropped to 5 minutes",
    stop_closed: "stopped: the pane was closed to agents",
    stop_gone: "stopped: the agent left",
    stop_no_proof: "stopped: a ping never reached the conversation",
};

pub const ES: Warm = Warm {
    row: "Mantener en caché…",
    row_for: "Mantener en caché durante",
    row_on: "En caché · quedan {left}",
    stop: "Dejar de mantener en caché",
    chip_cold: "frío",
    warm: "en caché · se enfría en {left}",
    cold: "frío desde las {time}",
    unmeasured: "caché sin medir",
    holds: "contiene {tokens}",
    wake: "un mensaje ahora reescribe {tokens}",
    life_hour: "caché de 1 hora",
    life_five: "caché de 5 minutos (uso excedido)",
    proved: "{n} pings confirmaron la caché · último {time}",
    armed: "frío ahora: empieza con el próximo mensaje",
    no_claude: "solo paneles de Claude Code",
    no_asleep: "dormido: despierta en frío",
    no_closed: "cerrado a los agentes: ábrelo para mantenerlo",
    no_reading: "aún no hay lectura de la caché",
    no_five: "caché de 5 minutos: haría ping cada 4 minutos",
    stop_expired: "detenido: pasaron las {hours} h",
    stop_cold: "detenido: la caché ya estaba fría a las {time}",
    stop_missed: "detenido: no pudo hacer ping antes de las {time} ({why})",
    stop_failed: "detenido: un ping falló ({why})",
    stop_five: "detenido: la caché bajó a 5 minutos",
    stop_closed: "detenido: el panel se cerró a los agentes",
    stop_gone: "detenido: el agente se fue",
    stop_no_proof: "detenido: un ping no llegó a la conversación",
};

pub const DE: Warm = Warm {
    row: "Warm halten…",
    row_for: "Warm halten für",
    row_on: "Warm halten · noch {left}",
    stop: "Nicht mehr warm halten",
    chip_cold: "kalt",
    warm: "im Cache · kalt in {left}",
    cold: "kalt seit {time}",
    unmeasured: "Cache nicht gemessen",
    holds: "enthält {tokens}",
    wake: "eine Nachricht schreibt jetzt {tokens} neu",
    life_hour: "1-Stunden-Cache",
    life_five: "5-Minuten-Cache (Nutzung überschritten)",
    proved: "{n} Pings fanden den Cache warm · zuletzt {time}",
    armed: "jetzt kalt: beginnt mit der nächsten Nachricht",
    no_claude: "nur Claude-Code-Bereiche",
    no_asleep: "schläft: wacht kalt auf",
    no_closed: "für Agenten gesperrt: zum Warmhalten öffnen",
    no_reading: "noch keine Cache-Messung",
    no_five: "5-Minuten-Cache: es würde alle 4 Minuten pingen",
    stop_expired: "beendet: {hours} h sind um",
    stop_cold: "beendet: der Cache war um {time} schon kalt",
    stop_missed: "beendet: kein Ping vor {time} möglich ({why})",
    stop_failed: "beendet: ein Ping schlug fehl ({why})",
    stop_five: "beendet: der Cache fiel auf 5 Minuten",
    stop_closed: "beendet: der Bereich wurde für Agenten gesperrt",
    stop_gone: "beendet: der Agent ist weg",
    stop_no_proof: "beendet: ein Ping kam nie im Gespräch an",
};

pub const FR: Warm = Warm {
    row: "Garder au chaud…",
    row_for: "Garder au chaud pendant",
    row_on: "Au chaud · encore {left}",
    stop: "Ne plus garder au chaud",
    chip_cold: "froid",
    warm: "en cache · froid dans {left}",
    cold: "froid depuis {time}",
    unmeasured: "cache non mesuré",
    holds: "contient {tokens}",
    wake: "un message réécrit maintenant {tokens}",
    life_hour: "cache d'une heure",
    life_five: "cache de 5 minutes (dépassement d'usage)",
    proved: "{n} pings ont trouvé le cache chaud · dernier à {time}",
    armed: "froid maintenant : commence au prochain message",
    no_claude: "volets Claude Code seulement",
    no_asleep: "endormi : il se réveille à froid",
    no_closed: "fermé aux agents : ouvrez-le pour le garder au chaud",
    no_reading: "pas encore de mesure du cache",
    no_five: "cache de 5 minutes : un ping toutes les 4 minutes",
    stop_expired: "arrêté : les {hours} h sont écoulées",
    stop_cold: "arrêté : le cache était déjà froid à {time}",
    stop_missed: "arrêté : aucun ping possible avant {time} ({why})",
    stop_failed: "arrêté : un ping a échoué ({why})",
    stop_five: "arrêté : le cache est passé à 5 minutes",
    stop_closed: "arrêté : le volet a été fermé aux agents",
    stop_gone: "arrêté : l'agent est parti",
    stop_no_proof: "arrêté : un ping n'a jamais atteint la conversation",
};

pub const RU: Warm = Warm {
    row: "Держать в кеше…",
    row_for: "Держать в кеше",
    row_on: "В кеше · осталось {left}",
    stop: "Больше не держать в кеше",
    chip_cold: "остыл",
    warm: "в кеше · остынет через {left}",
    cold: "остыл в {time}",
    unmeasured: "кеш не измерен",
    holds: "содержит {tokens}",
    wake: "сообщение сейчас перепишет {tokens}",
    life_hour: "кеш на 1 час",
    life_five: "кеш на 5 минут (сверх лимита)",
    proved: "пингов с тёплым кешем: {n} · последний в {time}",
    armed: "сейчас остыл: начнётся со следующего сообщения",
    no_claude: "только панели Claude Code",
    no_asleep: "спит: проснётся с холодным кешем",
    no_closed: "закрыта для агентов: откройте, чтобы держать в кеше",
    no_reading: "кеш ещё не измерен",
    no_five: "кеш на 5 минут: пинг каждые 4 минуты",
    stop_expired: "остановлено: {hours} ч прошли",
    stop_cold: "остановлено: кеш уже остыл в {time}",
    stop_missed: "остановлено: не удалось пингануть до {time} ({why})",
    stop_failed: "остановлено: пинг не удался ({why})",
    stop_five: "остановлено: кеш упал до 5 минут",
    stop_closed: "остановлено: панель закрыли для агентов",
    stop_gone: "остановлено: агент ушёл",
    stop_no_proof: "остановлено: пинг не дошёл до разговора",
};

pub const ZH: Warm = Warm {
    row: "保持缓存…",
    row_for: "保持缓存时长",
    row_on: "保持缓存 · 剩余 {left}",
    stop: "停止保持缓存",
    chip_cold: "已冷",
    warm: "已缓存 · {left} 后变冷",
    cold: "{time} 起已变冷",
    unmeasured: "缓存未测量",
    holds: "包含 {tokens}",
    wake: "现在发消息会重写 {tokens}",
    life_hour: "1 小时缓存",
    life_five: "5 分钟缓存（超出用量）",
    proved: "{n} 次 ping 确认缓存仍热 · 最近 {time}",
    armed: "现已变冷：从下一条消息开始",
    no_claude: "仅限 Claude Code 窗格",
    no_asleep: "已休眠：唤醒时缓存是冷的",
    no_closed: "对智能体关闭：打开后才能保持缓存",
    no_reading: "还没有缓存读数",
    no_five: "5 分钟缓存：每 4 分钟就要 ping 一次",
    stop_expired: "已停止：{hours} 小时已到",
    stop_cold: "已停止：缓存在 {time} 已经变冷",
    stop_missed: "已停止：{time} 前无法 ping（{why}）",
    stop_failed: "已停止：一次 ping 失败（{why}）",
    stop_five: "已停止：缓存降为 5 分钟",
    stop_closed: "已停止：窗格已对智能体关闭",
    stop_gone: "已停止：智能体已离开",
    stop_no_proof: "已停止：一次 ping 没有进入对话",
};

pub const JA: Warm = Warm {
    row: "キャッシュを保つ…",
    row_for: "キャッシュを保つ時間",
    row_on: "キャッシュ保持中 · 残り {left}",
    stop: "キャッシュの保持をやめる",
    chip_cold: "冷",
    warm: "キャッシュ済み · {left} で冷える",
    cold: "{time} から冷えている",
    unmeasured: "キャッシュ未計測",
    holds: "{tokens} を保持",
    wake: "今メッセージを送ると {tokens} を書き直す",
    life_hour: "1 時間キャッシュ",
    life_five: "5 分キャッシュ（使用量超過）",
    proved: "{n} 回の ping でキャッシュを確認 · 最後 {time}",
    armed: "今は冷えている：次のメッセージから始まる",
    no_claude: "Claude Code のペインのみ",
    no_asleep: "スリープ中：冷えた状態で起きる",
    no_closed: "エージェントに閉じている：開けば保てる",
    no_reading: "まだキャッシュの計測がない",
    no_five: "5 分キャッシュ：4 分ごとに ping が必要",
    stop_expired: "停止：{hours} 時間が過ぎた",
    stop_cold: "停止：{time} にはもう冷えていた",
    stop_missed: "停止：{time} までに ping できなかった（{why}）",
    stop_failed: "停止：ping が失敗した（{why}）",
    stop_five: "停止：キャッシュが 5 分になった",
    stop_closed: "停止：ペインがエージェントに閉じられた",
    stop_gone: "停止：エージェントがいなくなった",
    stop_no_proof: "停止：ping が会話に届かなかった",
};

pub const KO: Warm = Warm {
    row: "캐시 유지…",
    row_for: "캐시 유지 시간",
    row_on: "캐시 유지 중 · {left} 남음",
    stop: "캐시 유지 중지",
    chip_cold: "식음",
    warm: "캐시됨 · {left} 후 식음",
    cold: "{time}부터 식음",
    unmeasured: "캐시 측정 안 됨",
    holds: "{tokens} 보유",
    wake: "지금 메시지를 보내면 {tokens}를 다시 씀",
    life_hour: "1시간 캐시",
    life_five: "5분 캐시 (사용량 초과)",
    proved: "ping {n}회가 캐시를 확인 · 마지막 {time}",
    armed: "지금은 식음: 다음 메시지부터 시작",
    no_claude: "Claude Code 창만 가능",
    no_asleep: "잠듦: 식은 채로 깨어남",
    no_closed: "에이전트에 닫힘: 열어야 유지할 수 있음",
    no_reading: "아직 캐시 측정값 없음",
    no_five: "5분 캐시: 4분마다 ping 필요",
    stop_expired: "중지됨: {hours}시간이 지남",
    stop_cold: "중지됨: {time}에 이미 식어 있었음",
    stop_missed: "중지됨: {time} 전에 ping 못 함 ({why})",
    stop_failed: "중지됨: ping 실패 ({why})",
    stop_five: "중지됨: 캐시가 5분으로 바뀜",
    stop_closed: "중지됨: 창이 에이전트에 닫힘",
    stop_gone: "중지됨: 에이전트가 떠남",
    stop_no_proof: "중지됨: ping이 대화에 닿지 않음",
};

pub const HI: Warm = Warm {
    row: "कैश गर्म रखें…",
    row_for: "कैश गर्म रखें, इतनी देर",
    row_on: "कैश गर्म · {left} बाकी",
    stop: "कैश गर्म रखना बंद करें",
    chip_cold: "ठंडा",
    warm: "कैश में · {left} में ठंडा",
    cold: "{time} से ठंडा",
    unmeasured: "कैश नहीं मापा गया",
    holds: "{tokens} रखता है",
    wake: "अभी संदेश भेजने पर {tokens} दोबारा लिखा जाएगा",
    life_hour: "1 घंटे का कैश",
    life_five: "5 मिनट का कैश (उपयोग सीमा पार)",
    proved: "{n} ping ने कैश गर्म पाया · आख़िरी {time}",
    armed: "अभी ठंडा: अगले संदेश से शुरू होगा",
    no_claude: "केवल Claude Code पेन",
    no_asleep: "सो रहा है: ठंडा जागेगा",
    no_closed: "एजेंटों के लिए बंद: गर्म रखने के लिए खोलें",
    no_reading: "अभी कैश का माप नहीं",
    no_five: "5 मिनट का कैश: हर 4 मिनट ping करना पड़ेगा",
    stop_expired: "रुका: {hours} घंटे पूरे हुए",
    stop_cold: "रुका: {time} तक कैश ठंडा हो चुका था",
    stop_missed: "रुका: {time} से पहले ping नहीं हो सका ({why})",
    stop_failed: "रुका: एक ping विफल रहा ({why})",
    stop_five: "रुका: कैश 5 मिनट का हो गया",
    stop_closed: "रुका: पेन एजेंटों के लिए बंद किया गया",
    stop_gone: "रुका: एजेंट चला गया",
    stop_no_proof: "रुका: एक ping बातचीत तक नहीं पहुँचा",
};

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> [&'static Warm; 9] {
        [&EN, &ES, &DE, &FR, &RU, &ZH, &JA, &KO, &HI]
    }

    /// Every language keeps every placeholder its English row has, so a
    /// translation can never drop the time left or the token count.
    #[test]
    fn every_language_keeps_every_placeholder() {
        let rows = |w: &Warm| -> Vec<&'static str> {
            vec![
                w.row_on,
                w.warm,
                w.cold,
                w.holds,
                w.wake,
                w.proved,
                w.stop_expired,
                w.stop_cold,
                w.stop_missed,
                w.stop_failed,
            ]
        };
        let en = rows(&EN);
        for w in all() {
            for (e, x) in en.iter().zip(rows(w)) {
                for ph in ["{left}", "{time}", "{tokens}", "{n}", "{hours}", "{why}"] {
                    assert_eq!(e.contains(ph), x.contains(ph), "{ph} in {x:?} vs {e:?}");
                }
            }
        }
    }
}
