use rumqttc::{AsyncClient, Event, MqttOptions, Outgoing, Packet, QoS, Transport};
use serde_json::{Value, json};
use std::time::Duration;
use yoto_domain::*;
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum CommandResult {
    Sent,
    Accepted,
    Observed { status: Value },
}
pub fn encode(command: &PlayerCommand) -> Result<(&'static str, Value)> {
    Ok(match command{
 PlayerCommand::Volume{value}=>("volume/set",json!({"volume":value.value()})),
 PlayerCommand::Ambient{r,g,b}=>("ambients/set",json!({"r":r,"g":g,"b":b})),
 PlayerCommand::SleepTimer{seconds}=>("sleep-timer/set",json!({"seconds":seconds})),
 PlayerCommand::Reboot=>("reboot",json!({})),
 PlayerCommand::Start{card,chapter,track,seconds}=>{let mut v=json!({"uri":format!("https://yoto.io/{card}"),"secondsIn":seconds});if let Some(c)=chapter{v["chapterKey"]=json!(c.as_str());}
 if let Some(t)=track{v["trackKey"]=json!(t.as_str());}("card/start",v)},
 PlayerCommand::Stop=>("card/stop",json!({})),PlayerCommand::Pause=>("card/pause",json!({})),PlayerCommand::Resume=>("card/resume",json!({})),
 PlayerCommand::BluetoothOn=>return Err(Failure::Compatibility("The published Bluetooth action/mode values are incomplete. Activation needs a confirmed model-specific contract.".into())),
 PlayerCommand::BluetoothOff=>("bluetooth/off",json!({})),
 PlayerCommand::BluetoothDeleteBond{..}|PlayerCommand::BluetoothConnect{..}=>return Err(Failure::Compatibility("The Bluetooth address payload is not specified by the public contract.".into())),
 PlayerCommand::BluetoothDisconnect=>("bluetooth/disconnect",json!({})),PlayerCommand::BluetoothState=>("bluetooth/state",json!({})),
 PlayerCommand::DisplayPreview{icon}=>("display/preview",json!({"uri":format!("yoto:#{icon}"),"timeout":5,"animated":0})),
 PlayerCommand::Events=>("events/request",json!({})),PlayerCommand::Status=>("status/request",json!({}))})
}
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, timeout};

#[derive(Default, Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Live {
    pub connected: bool,
    pub status: Value,
    pub playback: Value,
    pub updated: u64,
    #[serde(default)]
    pub event_sequence: u64,
}
impl Live {
    fn observe(&mut self, prefix: &str, topic: &str, value: &Value) {
        if topic == format!("{prefix}/data/status") {
            let data = value.get("status").unwrap_or(value);
            if !data.is_object() {
                return;
            }
            self.status = data.clone();
        } else if topic == format!("{prefix}/data/events") {
            let data = value
                .get("events")
                .or_else(|| value.get("event"))
                .filter(|v| v.is_object())
                .unwrap_or(value);
            if !data.is_object() {
                return;
            }
            if let (Some(old), Some(new)) = (
                self.playback["eventUtc"].as_u64(),
                data["eventUtc"].as_u64(),
            ) && old > new
            {
                return;
            }
            if data.get("playbackStatus").is_some()
                || data.get("position").is_some()
                || data.get("trackKey").is_some()
            {
                self.playback = data.clone();
                self.updated = crate::now();
                self.event_sequence = self.event_sequence.wrapping_add(1);
            }
        }
    }
}
struct Request {
    command: PlayerCommand,
    reply: oneshot::Sender<Result<CommandResult>>,
}
#[derive(Clone)]
pub(crate) struct Link {
    tx: mpsc::Sender<Request>,
    live: watch::Receiver<Live>,
    viewed: watch::Sender<Option<Instant>>,
    created: Instant,
}
impl Link {
    pub(crate) fn open(device: &Device, token: &str) -> Self {
        let mut options = MqttOptions::new(
            format!("DASH{}", device.id),
            "wss://aqrphjqbp3u2z-ats.iot.eu-west-2.amazonaws.com/mqtt",
            443,
        );
        options.set_transport(Transport::wss_with_default_config());
        options.set_keep_alive(Duration::from_secs(30));
        options.set_credentials(
            format!(
                "{}?x-amz-customauthorizer-name=PublicJWTAuthorizer",
                device.id
            ),
            token,
        );
        Self::start(&device.id, options)
    }
    fn start(id: &DeviceId, options: MqttOptions) -> Self {
        let (tx, rx) = mpsc::channel(1);
        let (updates, live) = watch::channel(Live::default());
        let (viewed, seen) = watch::channel(None);
        let prefix = format!("device/{id}");
        tokio::spawn(async move {
            // Drop the entire MQTT event loop on disconnect, including unsent packets.
            // Only a fresh request can create another transport.
            let _ = drive(prefix, options, rx, updates, seen).await;
        });
        Self {
            tx,
            live,
            viewed,
            created: Instant::now(),
        }
    }
    pub(crate) fn expired(&self) -> bool {
        self.tx.is_closed()
    }
    pub(crate) fn retry(&self) -> bool {
        self.expired() && self.created.elapsed() >= Duration::from_secs(15)
    }
    pub(crate) fn read(&self) -> Live {
        if self.expired() {
            return Live::default();
        }
        self.viewed.send_replace(Some(Instant::now()));
        self.live.borrow().clone()
    }
    pub(crate) async fn send(&self, command: PlayerCommand) -> Result<CommandResult> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(Request { command, reply })
            .await
            .map_err(|_| Failure::Connection)?;
        timeout(Duration::from_secs(18), result)
            .await
            .map_err(|_| Failure::Ambiguous)?
            .map_err(|_| Failure::Ambiguous)?
    }
}

struct TransportLoop {
    client: AsyncClient,
    events: rumqttc::EventLoop,
    prefix: String,
    updates: watch::Sender<Live>,
}
impl TransportLoop {
    async fn poll(&mut self) -> Result<Event> {
        let event = self.events.poll().await.map_err(|_| Failure::Connection)?;
        if let Event::Incoming(Packet::Publish(p)) = &event
            && !p.retain
            && p.payload.len() <= 64_000
            && let Ok(data) = serde_json::from_slice::<Value>(&p.payload)
        {
            self.updates
                .send_modify(|live| live.observe(&self.prefix, &p.topic, &data));
        }
        Ok(event)
    }
    async fn connect(&mut self) -> Result<()> {
        let mut remaining = 3;
        while remaining > 0 {
            match self.poll().await? {
                Event::Incoming(Packet::ConnAck(_)) => {
                    for topic in ["response", "data/status", "data/events"] {
                        self.client
                            .subscribe(format!("{}/{topic}", self.prefix), QoS::AtMostOnce)
                            .await
                            .map_err(|_| Failure::Connection)?;
                    }
                }
                Event::Incoming(Packet::SubAck(ack)) => {
                    if ack
                        .return_codes
                        .iter()
                        .any(|c| matches!(c, rumqttc::SubscribeReasonCode::Failure))
                    {
                        return Err(Failure::Connection);
                    }
                    remaining -= 1;
                }
                _ => {}
            }
        }
        self.updates.send_modify(|v| v.connected = true);
        Ok(())
    }
    async fn publish(&mut self, suffix: &str, payload: &Value) -> Result<()> {
        self.client
            .publish(
                format!("{}/command/{suffix}", self.prefix),
                QoS::AtMostOnce,
                false,
                serde_json::to_vec(payload).map_err(crate::storage)?,
            )
            .await
            .map_err(|_| Failure::Connection)?;
        loop {
            if matches!(self.poll().await?, Event::Outgoing(Outgoing::Publish(_))) {
                return Ok(());
            }
        }
    }
    async fn reply(&mut self, command: &PlayerCommand, payload: &Value) -> Result<CommandResult> {
        if matches!(
            command,
            PlayerCommand::Start { .. }
                | PlayerCommand::Pause
                | PlayerCommand::Resume
                | PlayerCommand::Stop
                | PlayerCommand::BluetoothDisconnect
                | PlayerCommand::BluetoothOff
        ) {
            return Ok(CommandResult::Sent);
        }
        loop {
            let Event::Incoming(Packet::Publish(p)) =
                self.poll().await.map_err(|_| Failure::Ambiguous)?
            else {
                continue;
            };
            if p.retain || p.payload.len() > 64_000 {
                continue;
            }
            let Ok(status) = serde_json::from_slice::<Value>(&p.payload) else {
                continue;
            };
            if observation_matches(command, &p.topic, &self.prefix, false) {
                return Ok(CommandResult::Observed { status });
            }
            if p.topic == format!("{}/response", self.prefix)
                && response_matches(&status, command, payload)
            {
                if status["status"]
                    .as_object()
                    .is_some_and(|s| s.values().any(|v| v == "FAIL"))
                {
                    return Err(Failure::Validation(
                        "The player rejected the command".into(),
                    ));
                }
                if !matches!(command, PlayerCommand::Status | PlayerCommand::Events) {
                    return Ok(CommandResult::Accepted);
                }
            }
        }
    }
}

async fn drive(
    prefix: String,
    options: MqttOptions,
    mut rx: mpsc::Receiver<Request>,
    updates: watch::Sender<Live>,
    seen: watch::Receiver<Option<Instant>>,
) -> Result<()> {
    let (client, events) = AsyncClient::new(options, 8);
    let mut link = TransportLoop {
        client,
        events,
        prefix,
        updates,
    };
    timeout(Duration::from_secs(10), link.connect())
        .await
        .map_err(|_| Failure::Connection)??;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut used = Instant::now();
    let mut probe = None::<Instant>;
    loop {
        tokio::select! {
            message=rx.recv()=>{
                let Some(Request{command,reply})=message else{return Ok(())};
                if reply.is_closed(){continue}
                used=Instant::now();
                let (suffix,payload)=encode(&command)?;
                timeout(Duration::from_secs(3),link.publish(suffix,&payload)).await.map_err(|_|Failure::Ambiguous)??;
                let result=timeout(Duration::from_secs(4),link.reply(&command,&payload)).await;
                let broken=matches!(result,Ok(Err(Failure::Ambiguous)));
                let _=reply.send(result.unwrap_or(Ok(CommandResult::Sent)));
                if broken{return Err(Failure::Ambiguous)}
                if matches!(command,PlayerCommand::BluetoothOff|PlayerCommand::BluetoothDisconnect|PlayerCommand::Start{..}){
                    probe=None;
                }
            }
            _=tick.tick()=>{
                let watching=seen.borrow().is_some_and(|t|t.elapsed()<Duration::from_secs(8));
                if watching {
                    used=Instant::now();
                    if probe.is_none_or(|t|t.elapsed()>=Duration::from_secs(60)){
                        for suffix in ["status/request","events/request"]{
                            timeout(Duration::from_secs(4),link.publish(suffix,&json!({}))).await.map_err(|_|Failure::Connection)??;
                        }
                        probe=Some(Instant::now());
                    }
                } else if used.elapsed()>=Duration::from_secs(90){return Ok(())}
            }
            event=link.poll()=>{event?;}
        }
    }
}
fn response_matches(status: &Value, command: &PlayerCommand, payload: &Value) -> bool {
    let resource = match command {
        PlayerCommand::Volume { .. } => "volume",
        PlayerCommand::Ambient { .. } => "ambients",
        PlayerCommand::SleepTimer { .. } => "sleep-timer",
        PlayerCommand::Reboot => "reboot",
        PlayerCommand::DisplayPreview { .. } => "display",
        PlayerCommand::Events => "events",
        PlayerCommand::Status => "status",
        // The public card/Bluetooth response uses a shared resource and no command discriminator.
        // Even identical {} bodies cannot prove which action was accepted; report actual Sent only.
        PlayerCommand::Start { .. }
        | PlayerCommand::Stop
        | PlayerCommand::Pause
        | PlayerCommand::Resume
        | PlayerCommand::BluetoothOn
        | PlayerCommand::BluetoothOff
        | PlayerCommand::BluetoothDeleteBond { .. }
        | PlayerCommand::BluetoothConnect { .. }
        | PlayerCommand::BluetoothDisconnect
        | PlayerCommand::BluetoothState => return false,
    };
    let Some(status) = status.get("status") else {
        return false;
    };
    matches!(
        status.get(resource).and_then(Value::as_str),
        Some("OK" | "FAIL")
    ) && status
        .get("req_body")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .as_ref()
        == Some(payload)
}
fn observation_matches(command: &PlayerCommand, topic: &str, prefix: &str, retained: bool) -> bool {
    if retained {
        return false;
    }
    match command {
        PlayerCommand::Status => topic == format!("{prefix}/data/status"),
        PlayerCommand::Events => topic == format!("{prefix}/data/events"),
        PlayerCommand::Volume { .. }
        | PlayerCommand::Ambient { .. }
        | PlayerCommand::SleepTimer { .. }
        | PlayerCommand::Reboot
        | PlayerCommand::Start { .. }
        | PlayerCommand::Stop
        | PlayerCommand::Pause
        | PlayerCommand::Resume
        | PlayerCommand::BluetoothOn
        | PlayerCommand::BluetoothOff
        | PlayerCommand::BluetoothDeleteBond { .. }
        | PlayerCommand::BluetoothConnect { .. }
        | PlayerCommand::BluetoothDisconnect
        | PlayerCommand::BluetoothState
        | PlayerCommand::DisplayPreview { .. } => false,
    }
}
pub fn availability(device: &Device, command: &PlayerCommand) -> Result<()> {
    match command {
        PlayerCommand::Ambient{..}|PlayerCommand::DisplayPreview{..} => {
            if device.product.as_deref()!=Some("v2") { return Err(Failure::Compatibility(format!("No verified public capability mapping for {:?} on model {:?}. Model-specific commands are unavailable until that mapping is established.",command,device.product))); }
        }
        PlayerCommand::BluetoothOff|PlayerCommand::BluetoothDisconnect=>{},
        PlayerCommand::BluetoothState=>return Err(Failure::Compatibility("The Bluetooth-state response topic/correlation is not documented; a current observation cannot be confirmed.".into())),
        PlayerCommand::BluetoothOn|PlayerCommand::BluetoothDeleteBond{..}|PlayerCommand::BluetoothConnect{..}=>{ encode(command)?; }
        PlayerCommand::Volume{..}|PlayerCommand::SleepTimer{..}|PlayerCommand::Reboot|PlayerCommand::Start{..}|PlayerCommand::Stop|PlayerCommand::Pause|PlayerCommand::Resume|PlayerCommand::Events|PlayerCommand::Status=>{},
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acknowledgements_match_identity_body_and_observation_kind() {
        let pause = json!({"status":{"card":"OK","req_body":"{}"}});
        assert!(!response_matches(&pause, &PlayerCommand::Pause, &json!({})));
        assert!(!response_matches(
            &pause,
            &PlayerCommand::Reboot,
            &json!({})
        ));
        assert!(response_matches(
            &json!({"status":{"reboot":"OK","req_body":"{}"}}),
            &PlayerCommand::Reboot,
            &json!({})
        ));
        assert!(!observation_matches(
            &PlayerCommand::Status,
            "device/x/data/events",
            "device/x",
            false
        ));
        assert!(!observation_matches(
            &PlayerCommand::Status,
            "device/x/data/status",
            "device/x",
            true
        ));
        assert!(observation_matches(
            &PlayerCommand::Status,
            "device/x/data/status",
            "device/x",
            false
        ));
    }
}
#[cfg(test)]
mod transport_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn packet(stream: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
        let header = stream.read_u8().await.unwrap();
        let mut size = 0;
        let mut mult = 1;
        loop {
            let b = stream.read_u8().await.unwrap();
            size += (b & 127) as usize * mult;
            if b & 128 == 0 {
                break;
            }
            mult *= 128;
        }
        let mut body = vec![0; size];
        stream.read_exact(&mut body).await.unwrap();
        (header, body)
    }
    async fn publish(stream: &mut tokio::net::TcpStream, topic: &str, value: Value, retain: bool) {
        let mut body = vec![];
        body.extend((topic.len() as u16).to_be_bytes());
        body.extend(topic.as_bytes());
        body.extend(serde_json::to_vec(&value).unwrap());
        let mut wire = vec![0x30 | u8::from(retain)];
        let mut len = body.len();
        loop {
            let b = (len % 128) as u8;
            len /= 128;
            wire.push(b | if len > 0 { 128 } else { 0 });
            if len == 0 {
                break;
            }
        }
        wire.extend(body);
        stream.write_all(&wire).await.unwrap();
    }
    #[tokio::test]
    async fn dashboard_reads_live_messages_then_clears_on_disconnect() {
        timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let link = Link::start(
                &DeviceId::new("x").unwrap(),
                MqttOptions::new("DASHx", "127.0.0.1", port),
            );
            link.read();
            let (mut stream, _) = listener.accept().await.unwrap();
            assert_eq!(packet(&mut stream).await.0 >> 4, 1);
            stream.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            for _ in 0..3 {
                let (_, body) = packet(&mut stream).await;
                stream
                    .write_all(&[0x90, 3, body[0], body[1], 0])
                    .await
                    .unwrap();
            }
            for suffix in ["status", "events"] {
                let (_, body) = packet(&mut stream).await;
                assert!(
                    body[2..].starts_with(format!("device/x/command/{suffix}/request").as_bytes())
                );
            }
            publish(
                &mut stream,
                "device/x/data/status",
                json!({"status":{"batteryLevel":72,"cardInserted":true}}),
                false,
            )
            .await;
            publish(
                &mut stream,
                "device/x/data/events",
                json!({"position":23,"playbackStatus":"playing"}),
                false,
            )
            .await;
            while link.read().playback["position"] != 23 {
                tokio::task::yield_now().await;
            }
            assert_eq!(link.read().status["batteryLevel"], 72);
            assert!(link.read().connected);
            drop(stream);
            while !link.expired() {
                tokio::task::yield_now().await;
            }
            assert!(!link.read().connected);
            assert!(link.read().status.is_null());
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn consecutive_card_controls_flush_without_waiting_for_replies() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let device = Device {
            id: DeviceId::new("x").unwrap(),
            name: "Test".into(),
            online: true,
            firmware: None,
            product: None,
            extra: Default::default(),
        };
        let broker = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert_eq!(packet(&mut stream).await.0 >> 4, 1);
            stream.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            for _ in 0..3 {
                let (header, body) = packet(&mut stream).await;
                assert_eq!(header >> 4, 8);
                stream
                    .write_all(&[0x90, 3, body[0], body[1], 0])
                    .await
                    .unwrap();
            }
            for action in [
                "card/start",
                "card/pause",
                "card/resume",
                "card/stop",
                "bluetooth/disconnect",
                "bluetooth/off",
            ] {
                let (header, body) = packet(&mut stream).await;
                assert_eq!(header, 0x30);
                let n = u16::from_be_bytes([body[0], body[1]]) as usize;
                assert_eq!(
                    &body[2..2 + n],
                    format!("device/x/command/{action}").as_bytes()
                );
                // No response. The sender must finish without a timeout or a broker disconnect.
            }
        });
        let start = tokio::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(2), async {
            let link = Link::start(&device.id, MqttOptions::new("DASHx", "127.0.0.1", port));
            for command in [
                PlayerCommand::Start {
                    card: CardId::new("card-one").unwrap(),
                    chapter: None,
                    track: None,
                    seconds: 0,
                },
                PlayerCommand::Pause,
                PlayerCommand::Resume,
                PlayerCommand::Stop,
                PlayerCommand::BluetoothDisconnect,
                PlayerCommand::BluetoothOff,
            ] {
                availability(&device, &command).unwrap();
                assert!(matches!(
                    link.send(command).await.unwrap(),
                    CommandResult::Sent
                ));
            }
            broker.await.unwrap();
        })
        .await
        .unwrap();
        eprintln!(
            "Four consecutive local playback commands completed in {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn real_transport_ignores_other_command_and_retained_or_unrelated_observations() {
        for command in [PlayerCommand::Reboot, PlayerCommand::Status] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let broker = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert_eq!(packet(&mut stream).await.0 >> 4, 1);
                stream.write_all(&[0x20, 2, 0, 0]).await.unwrap();
                loop {
                    let (header, body) = packet(&mut stream).await;
                    match header >> 4 {
                        8 => stream
                            .write_all(&[0x90, 3, body[0], body[1], 0])
                            .await
                            .unwrap(),
                        3 => break,
                        other => panic!("Unexpected MQTT packet {other}"),
                    }
                }
                publish(
                    &mut stream,
                    "device/x/response",
                    json!({"status":{"card":"OK","req_body":"{}"}}),
                    false,
                )
                .await;
                publish(
                    &mut stream,
                    "device/x/data/events",
                    json!({"stale":1}),
                    false,
                )
                .await;
                publish(
                    &mut stream,
                    "device/x/data/status",
                    json!({"stale":2}),
                    true,
                )
                .await;
                tokio::time::sleep(Duration::from_millis(30)).await;
                publish(
                    &mut stream,
                    "device/x/data/status",
                    json!({"current":3}),
                    false,
                )
                .await;
                publish(
                    &mut stream,
                    "device/x/response",
                    json!({"status":{"reboot":"OK","req_body":"{}"}}),
                    false,
                )
                .await;
                let mut end = [0; 2];
                let _ = stream.read(&mut end).await;
            });
            let device = Device {
                id: DeviceId::new("x").unwrap(),
                name: "Test".into(),
                online: true,
                firmware: None,
                product: Some("future-unknown".into()),
                extra: Default::default(),
            };
            assert!(availability(&device, &PlayerCommand::Ambient { r: 1, g: 2, b: 3 }).is_err());
            let options = MqttOptions::new("DASHx", "127.0.0.1", port);
            let result = Link::start(&device.id, options)
                .send(command.clone())
                .await
                .unwrap();
            match command {
                PlayerCommand::Reboot => assert!(matches!(result, CommandResult::Accepted)),
                PlayerCommand::Status => assert!(
                    matches!(result,CommandResult::Observed{status} if status==json!({"current":3}))
                ),
                PlayerCommand::Volume { .. }
                | PlayerCommand::Ambient { .. }
                | PlayerCommand::SleepTimer { .. }
                | PlayerCommand::Start { .. }
                | PlayerCommand::Stop
                | PlayerCommand::Pause
                | PlayerCommand::Resume
                | PlayerCommand::BluetoothOn
                | PlayerCommand::BluetoothOff
                | PlayerCommand::BluetoothDeleteBond { .. }
                | PlayerCommand::BluetoothConnect { .. }
                | PlayerCommand::BluetoothDisconnect
                | PlayerCommand::BluetoothState
                | PlayerCommand::DisplayPreview { .. }
                | PlayerCommand::Events => unreachable!(),
            }
            tokio::time::timeout(Duration::from_secs(2), broker)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
