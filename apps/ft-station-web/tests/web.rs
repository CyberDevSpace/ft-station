// SPDX-License-Identifier: GPL-3.0-only
//! The web build as a browser sees it: one WebSocket, the view, the events, the waterfall.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "what a test leans on fails the test, as in its body"
)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ft_station_web::{
    Access, Hub, Reach, lan_address, router, serve_by_setting, serve_to_network_by_setting,
};
use fts_engine::api::lotw::page::Stage;
use fts_engine::api::lotw::run::{Answer, Compared, Near, QUIET_BATCH, Question, Reply, Seen};
use fts_engine::api::lotw::tqsl::{Choice, Install, Location};
use fts_engine::api::{
    CatPort, Country, DecodeEvent, FreeBy, FreeCause, FreeChoice, Grid, HamlibUpdate, Kept, Level,
    LoginCheck, LotwRun, LotwStatus, Marks, Mode, Notes, Notice, Password, QsoEntry, RigModel,
    Rigs, SpectrumRow, Tx, UpdateCheck, UpdateFailure, UpdateFile, UpdateOffer, UpdateStatus,
    UpdateStep, UtcTime, Wave, Way, logbook,
};
use fts_engine::highlight::Highlighting;
use fts_engine::settings::{
    Alerts, AllTxt, Continent, CqTargets, Depth, Filter, Filtering, FreeFreq, Ignore, IgnoreList,
    ModeSwitch, News, Prefixes, Priority, PskReporter, PttMethod, Rig, RigKind, Save, SavePeriods,
    SerialParams, Sound, Web,
};
use fts_engine::{Engine, EngineCommand, EngineEvent, Options, Settings};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Page = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn serve(hub: Arc<Hub>, access: Access) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(ft_station_web::serve(listener, hub, access));
    addr
}

/// A server that takes every page for one open from `peer`, wherever it is open from.
async fn serve_as_from(hub: Arc<Hub>, peer: &str) -> SocketAddr {
    use axum::extract::{ConnectInfo, Request};
    use axum::middleware::{Next, from_fn};
    let peer: SocketAddr = peer.parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(hub, Access::default()).layer(from_fn(
        move |mut request: Request, next: Next| async move {
            request.extensions_mut().insert(ConnectInfo(peer));
            next.run(request).await
        },
    ));
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

/// The status of the answer to `GET /` at `addr`, asked by that address.
async fn status(addr: SocketAddr) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).await.unwrap();
    let code = answer.split(' ').nth(1).unwrap_or_default();
    code.parse().unwrap_or_else(|_| panic!("{answer}"))
}

async fn open(addr: SocketAddr) -> Page {
    connect_async(format!("ws://{addr}/ws")).await.unwrap().0
}

/// The next message, waiting a while for it.
async fn next(page: &mut Page) -> Message {
    tokio::time::timeout(Duration::from_secs(120), page.next())
        .await
        .expect("a message in time")
        .expect("the connection open")
        .expect("a message")
}

/// The next JSON message, the waterfall passed over.
async fn next_json(page: &mut Page) -> Value {
    loop {
        if let Message::Text(text) = next(page).await {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

fn decode(id: u64) -> EngineEvent {
    EngineEvent::Decode(DecodeEvent {
        id,
        mode: Mode::Ft8,
        period: 7,
        time: "101500".into(),
        snr: -10,
        dt: 0.1,
        freq: 1500,
        text: "CQ K1ABC FN42".into(),
        wave: Wave::Fast,
        apriori: None,
        low_confidence: false,
        marks: Marks::default(),
        to_me: false,
        caller: None,
        cq: true,
        rx_window: true,
        band_activity: true,
        number: Some(1),
        separator: None,
    })
}

/// A page is given the view first, then the events as they come and the waterfall in binary
/// frames; what it asks goes to the engine, all but ending the program.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_gets_the_view_then_the_events_and_its_commands_reach_the_engine() {
    let (tx, commands) = std::sync::mpsc::channel();
    let hub = Hub::new(move |c| {
        let _ = tx.send(c);
    });
    hub.publish(&EngineEvent::Started {
        version: "0.1.0".into(),
        settings: Settings::default(),
        config_dir: "/config".into(),
    });
    hub.publish(&decode(1));
    let addr = serve(hub.clone(), Access::default()).await;
    let mut page = open(addr).await;

    let first = next_json(&mut page).await;
    assert_eq!(first["view"]["version"], "0.1.0");
    assert_eq!(first["view"]["band_activity"][0]["text"], "CQ K1ABC FN42");
    assert_eq!(first["view"]["rx_frequency"][0]["decode"]["id"], 1);
    assert_eq!(first["view"]["decoding"], false);
    // The country filter as the page reads it: two lists, a switch for each, the continents.
    assert_eq!(
        first["view"]["settings"]["filter"],
        json!({ "exclude": false, "excluded": [], "hunt": false, "wanted": [], "continents": [] })
    );
    assert_eq!(first["view"]["countries"], json!([]));

    hub.publish(&EngineEvent::Hidden(3));
    assert_eq!(next_json(&mut page).await, json!({ "hidden": 3 }));
    // The countries of `cty.dat`, for the filter's lists.
    hub.publish(&EngineEvent::Countries(vec![Country {
        name: "Ukraine".into(),
        prefix: "UR".into(),
    }]));
    assert_eq!(
        next_json(&mut page).await,
        json!({ "countries": [{ "name": "Ukraine", "prefix": "UR" }] })
    );
    // "Decode" lit.
    hub.publish(&EngineEvent::Decoding(true));
    assert_eq!(next_json(&mut page).await, json!({ "decoding": true }));
    hub.publish(&EngineEvent::PlaybackDone);
    assert_eq!(next_json(&mut page).await, json!("playback_done"));
    // What "Auto" chose, for the status bar.
    hub.publish(&EngineEvent::FreeChoice(FreeChoice {
        cause: FreeCause::Auto,
        by: FreeBy::Waterfall,
        from: 1500,
        to: Some(1230),
        range: (200, 3000),
    }));
    assert_eq!(
        next_json(&mut page).await,
        json!({ "free_choice": {
            "cause": "auto", "by": "waterfall", "from": 1500, "to": 1230, "range": [200, 3000]
        }})
    );
    // The "Rig:" and "Port:" lists.
    hub.publish(&EngineEvent::Rigs(Rigs {
        hamlib: "Hamlib 4.6.5".into(),
        hamlib_error: None,
        library: "libhamlib.so.4".into(),
        models: vec![RigModel {
            model: 2028,
            name: "Kenwood TS-480".into(),
            port: CatPort::Serial,
            cat_ptt: true,
            mic_data: false,
        }],
        serial_ports: vec!["COM5".into()],
        omnirig: true,
        update: Some(HamlibUpdate {
            version: "4.7.2".into(),
            backed_up: Some(String::new()),
            ..HamlibUpdate::default()
        }),
    }));
    assert_eq!(
        next_json(&mut page).await,
        json!({ "rigs": {
            "hamlib": "Hamlib 4.6.5",
            "hamlib_error": null,
            "library": "libhamlib.so.4",
            "models": [{
                "model": 2028,
                "name": "Kenwood TS-480",
                "port": "serial",
                "cat_ptt": true,
                "mic_data": false
            }],
            "serial_ports": ["COM5"],
            "omnirig": true,
            "update": {
                "version": "4.7.2",
                "backed_up": "",
                "downloading": false,
                "restart": false,
                "error": null
            }
        }})
    );
    hub.publish(&EngineEvent::Spectrum(SpectrumRow {
        hz_per_bin: 2.9296875,
        bins: vec![0, 7, 255],
        ..SpectrumRow::default()
    }));
    match next(&mut page).await {
        Message::Binary(frame) => assert_eq!(frame.as_ref(), [0x01, 0, 7, 255]),
        other => panic!("{other:?}"),
    }
    // The first line of a period: its stamp before it, the spectrum under the waterfall after.
    hub.publish(&EngineEvent::Spectrum(SpectrumRow {
        hz_per_bin: 2.9296875,
        bins: vec![1, 2],
        graph: vec![26, 200],
        stamp: Some("12:00:15    20m".into()),
    }));
    let mut want = vec![0x03];
    want.extend_from_slice(b"12:00:15    20m");
    for want in [want, vec![0x01, 1, 2], vec![0x02, 26, 200]] {
        match next(&mut page).await {
            Message::Binary(frame) => assert_eq!(frame.as_ref(), want),
            other => panic!("{other:?}"),
        }
    }

    for text in [
        r#"{"rx_frequency":1200}"#,
        r#""enable_tx""#,
        r#""activity""#,
        r#"{"tune":true}"#,
        r#"{"tx_level":-12.5}"#,
        // "Decode", and a double click on the waterfall.
        r#""decode_again""#,
        // The settings' "Radio": its lists, "Test CAT", "Test PTT" and the dialog closed.
        r#""list_rigs""#,
        // "Update Hamlib" and "Revert Update".
        r#""update_hamlib""#,
        r#""revert_hamlib_update""#,
        r#"{"test_cat":{"kind":"hamlib","model":2028,"serial_port":"COM5","serial":{"baud":115200},"ptt":"cat"}}"#,
        r#"{"test_ptt":true}"#,
        r#"{"test_cat":null}"#,
        // What tab "1", DX Call, DX Grid, Report and Pounce send.
        r#"{"dx_call":"k1abc"}"#,
        r#"{"dx_grid":"FN42"}"#,
        r#"{"dx_grid":null}"#,
        r#"{"report":-5}"#,
        r#"{"message":{"tx":"Tx5","text":"TNX 73 GL"}}"#,
        // Enter in Tx5, and the settings' "Tx Macros".
        r#"{"add_macro":"gl es 73"}"#,
        r#"{"settings":{"macros":["GL ES 73","CQ DX"]}}"#,
        // A right-click on Tx5.
        r#"{"keep_tx5":true}"#,
        // File → "Delete all *.wav && *.c2 files in SaveDir", "Yes".
        r#""delete_saved""#,
        // File → "Open log directory", and the settings.
        r#""open_log_folder""#,
        // "Lookup", "Add", and "Yes" to replace a line of CALL3.TXT.
        r#""lookup_call3""#,
        r#"{"add_to_call3":{"replace":false}}"#,
        r#"{"add_to_call3":{"replace":true}}"#,
        // "Auto" by "Tx" and "Mode Now".
        r#""free_frequency""#,
        r#""mode_now""#,
        // "Select" by "Save Directory" and in "Open recordings", and a folder gone into.
        r#"{"browse":{"dir":null,"wav":false}}"#,
        r#"{"browse":{"dir":"/data/save","wav":true}}"#,
        r#"{"select":"Tx3"}"#,
        r#"{"now":"Tx2"}"#,
        r#""generate_messages""#,
        r#"{"pounce":true}"#,
        // What the menu "Save" and the settings' "Save Directory" send.
        r#"{"settings":{"save":{"periods":"decoded","dir":"/data/save","remove_after_30_days":true,"all_txt":"yearly"}}}"#,
        // What the tabs "Ignore" and "Others", a decode's menu and the settings' "Ignore List"
        // send.
        r#""ignore_dx_call""#,
        r#"{"ignore_decode":7}"#,
        r#"{"ignore_list":["K1ABC","w1aw"]}"#,
        r#""clear_ignored""#,
        r#""keep_ignored""#,
        r#"{"settings":{"priority":"farthest","mode_switch":{"enabled":true,"auto_call":3},"ignore":{"permanent":["W1AW"],"auto":false,"reset_minutes":30}}}"#,
        // What the filtering sends: "Filtering", its tabs "Filtering" and "Prefixes".
        r#"{"settings":{"filtering":{"enabled":false,"min_db":-12,"new_on_band":{"call":true},"prefixes":"exclude","prefix_lines":["20m:K1,+germany"],"cq_dx_from":"EU","cq_targets":"show_only","cq_target_list":["NA"],"callers":true}}}"#,
        // "Highlight orange:" and "Highlight blue:" of the settings' "Colors".
        r#"{"settings":{"highlighting":{"orange":true,"orange_list":"K1ABC,SP;","blue":false,"blue_list":""}}}"#,
        // What the settings' "Alerts" and the tab "Alerts" send, and "Test".
        r#"{"settings":{"alerts":{"enabled":true,"sounds":["my_call","dxcc_band","wanted"],"new":{"dxcc":true},"custom":["SP","FVE"]}}}"#,
        r#""test_alert""#,
        // The box of the tab "Heard by".
        r#"{"settings":{"psk_reporter":{"enabled":false,"antenna":"","heard_by":true}}}"#,
        // "Keep Tx on a quiet frequency" of the settings' tab "Automation".
        r#"{"settings":{"free_freq":{"after_switch":false,"wide":true,"follow":true}}}"#,
        // What the "UaHam" tab's switches and the settings' "Country Filter" send.
        r#"{"settings":{"filter":{"exclude":true,"excluded":["UA","UA9"],"hunt":false,"wanted":["JA"],"continents":["AS","EU"]}}}"#,
        // What the settings' "Web Interface" sends.
        r#"{"settings":{"web":{"lan":true}}}"#,
        // "Log QSO", as the page's window sends it.
        r#"{"log_qso":{"call":"F4BYA","grid":"JN19","mode":"FT8","start_ms":1797452550000,"end_ms":1797452595000,"freq_hz":7074417,"rst_sent":"+03","rst_rcvd":"+00","tx_power":"50","comment":"","name":"","keep_tx_power":true,"keep_comment":false}}"#,
        // The window "QSO log": what it asks for, a QSO changed, a QSO deleted.
        r#"{"logbook":{"asker":"page-x","find":"dl","span":"week","band":"20m","mode":null,"sort":"distance","ascending":true,"rows":500}}"#,
        r#"{"edit_qso":{"id":1798000000000123,"call":"K1ABC","time_s":1797452550,"mode":"FT8","freq":"14.075500","rst_sent":"-10","rst_rcvd":"","grid":"FN42","comment":""}}"#,
        r#"{"delete_qso":1798000000000123}"#,
        r#""shutdown""#,
    ] {
        page.send(Message::text(text)).await.unwrap();
    }
    let refusal = next_json(&mut page).await;
    assert_eq!(refusal["notice"]["level"], "error", "{refusal}");
    let got: Vec<_> = commands.try_iter().collect();
    assert_eq!(
        got,
        [
            EngineCommand::RxFrequency(1200),
            EngineCommand::EnableTx,
            EngineCommand::Activity,
            EngineCommand::Tune(true),
            EngineCommand::TxLevel(-12.5),
            EngineCommand::DecodeAgain,
            EngineCommand::ListRigs,
            EngineCommand::UpdateHamlib,
            EngineCommand::RevertHamlibUpdate,
            EngineCommand::TestCat(Some(Box::new(Rig {
                kind: RigKind::Hamlib,
                model: 2028,
                serial_port: "COM5".into(),
                serial: SerialParams {
                    baud: 115_200,
                    ..SerialParams::default()
                },
                ptt: PttMethod::Cat,
                ..Rig::default()
            }))),
            EngineCommand::TestPtt(true),
            EngineCommand::TestCat(None),
            EngineCommand::DxCall("k1abc".into()),
            EngineCommand::DxGrid(Grid::parse("FN42")),
            EngineCommand::DxGrid(None),
            EngineCommand::Report(-5),
            EngineCommand::Message {
                tx: Tx::Tx5,
                text: "TNX 73 GL".into()
            },
            EngineCommand::AddMacro("gl es 73".into()),
            EngineCommand::Settings(Box::new(Settings {
                macros: vec!["GL ES 73".into(), "CQ DX".into()],
                ..Settings::default()
            })),
            EngineCommand::KeepTx5(true),
            EngineCommand::DeleteSaved,
            EngineCommand::OpenLogFolder,
            EngineCommand::LookupCall3,
            EngineCommand::AddToCall3 { replace: false },
            EngineCommand::AddToCall3 { replace: true },
            EngineCommand::FreeFrequency,
            EngineCommand::ModeNow,
            EngineCommand::Browse {
                dir: None,
                wav: false
            },
            EngineCommand::Browse {
                dir: Some("/data/save".into()),
                wav: true
            },
            EngineCommand::Select(Tx::Tx3),
            EngineCommand::Now(Tx::Tx2),
            EngineCommand::GenerateMessages,
            EngineCommand::Pounce(true),
            EngineCommand::Settings(Box::new(Settings {
                save: Save {
                    periods: SavePeriods::Decoded,
                    dir: Some("/data/save".into()),
                    remove_after_30_days: true,
                    all_txt: AllTxt::Yearly,
                },
                ..Settings::default()
            })),
            EngineCommand::IgnoreDxCall,
            EngineCommand::IgnoreDecode(7),
            EngineCommand::IgnoreList(vec!["K1ABC".into(), "w1aw".into()]),
            EngineCommand::ClearIgnored,
            EngineCommand::KeepIgnored,
            EngineCommand::Settings(Box::new(Settings {
                priority: Priority::Farthest,
                mode_switch: ModeSwitch {
                    enabled: true,
                    auto_call: 3,
                    ..ModeSwitch::default()
                },
                ignore: Ignore {
                    permanent: IgnoreList::new(["W1AW"]),
                    auto: false,
                    reset_minutes: 30,
                },
                ..Settings::default()
            })),
            EngineCommand::Settings(Box::new(Settings {
                filtering: Filtering {
                    enabled: false,
                    min_db: -12,
                    new_on_band: News {
                        call: true,
                        ..News::default()
                    },
                    prefixes: Prefixes::Exclude,
                    prefix_lines: vec!["20m:K1,+germany".into()],
                    cq_dx_from: Some(Continent::Europe),
                    cq_targets: CqTargets::ShowOnly,
                    cq_target_list: vec!["NA".into()],
                    callers: true,
                    ..Filtering::default()
                },
                ..Settings::default()
            })),
            EngineCommand::Settings(Box::new(Settings {
                highlighting: Highlighting {
                    orange: true,
                    orange_list: "K1ABC,SP;".into(),
                    ..Highlighting::default()
                },
                ..Settings::default()
            })),
            EngineCommand::Settings(Box::new(Settings {
                alerts: Alerts {
                    enabled: true,
                    sounds: [Sound::MyCall, Sound::DxccBand, Sound::Wanted].into(),
                    new: News {
                        dxcc: true,
                        ..News::default()
                    },
                    custom: vec!["SP".into(), "FVE".into()],
                    ..Alerts::default()
                },
                ..Settings::default()
            })),
            EngineCommand::TestAlert,
            EngineCommand::Settings(Box::new(Settings {
                psk_reporter: PskReporter {
                    heard_by: true,
                    ..PskReporter::default()
                },
                ..Settings::default()
            })),
            EngineCommand::Settings(Box::new(Settings {
                free_freq: FreeFreq {
                    follow: true,
                    ..FreeFreq::default()
                },
                ..Settings::default()
            })),
            EngineCommand::Settings(Box::new(Settings {
                filter: Filter {
                    exclude: true,
                    excluded: vec!["UA".into(), "UA9".into()],
                    hunt: false,
                    wanted: vec!["JA".into()],
                    continents: vec![Continent::Asia, Continent::Europe],
                },
                ..Settings::default()
            })),
            EngineCommand::Settings(Box::new(Settings {
                web: Web {
                    lan: true,
                    ..Web::default()
                },
                ..Settings::default()
            })),
            EngineCommand::LogQso(Box::new(QsoEntry {
                call: "F4BYA".into(),
                grid: Grid::parse("JN19"),
                mode: Mode::Ft8,
                start_ms: 1_797_452_550_000,
                end_ms: 1_797_452_595_000,
                freq_hz: 7_074_417,
                rst_sent: "+03".into(),
                rst_rcvd: "+00".into(),
                tx_power: "50".into(),
                comment: String::new(),
                name: String::new(),
                keep_tx_power: true,
                keep_comment: false,
            })),
            EngineCommand::Logbook(logbook::Query {
                asker: "page-x".into(),
                find: "dl".into(),
                span: logbook::Span::Week,
                band: Some("20m".into()),
                mode: None,
                sort: logbook::Column::Distance,
                ascending: true,
                rows: 500,
            }),
            EngineCommand::EditQso(Box::new(logbook::Edit {
                id: 1_798_000_000_000_123,
                call: "K1ABC".into(),
                time_s: Some(1_797_452_550),
                mode: "FT8".into(),
                freq: "14.075500".into(),
                rst_sent: "-10".into(),
                rst_rcvd: String::new(),
                grid: "FN42".into(),
                comment: String::new(),
            })),
            EngineCommand::DeleteQso(1_798_000_000_000_123),
        ]
    );
}

/// "A newer version is out" reaches a page as the script reads it, a page that opens late finds
/// it in its view, and the page's three words for it reach the engine.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_told_of_a_newer_version_and_says_what_to_do_about_it() {
    let (tx, commands) = std::sync::mpsc::channel();
    let hub = Hub::new(move |c| {
        let _ = tx.send(c);
    });
    let releases = "https://github.com/CyberDevSpace/ft-station/releases";
    let offered = UpdateStatus {
        available: Some(UpdateOffer {
            version: "0.2.0".into(),
            notes: Notes {
                en: "- <b>Faster</b> decoding".into(),
                uk: "- Швидше декодування".into(),
            },
            way: Way::Install,
            file: Some(UpdateFile {
                name: "ft-station-windows-x86_64-setup.exe".into(),
                address: format!("{releases}/download/v0.2.0/ft-station-windows-x86_64-setup.exe"),
                size: 12_345_678,
            }),
            page: format!("{releases}/tag/v0.2.0"),
        }),
        ..UpdateStatus::default()
    };
    hub.publish(&EngineEvent::Update(offered.clone()));
    let addr = serve(hub.clone(), Access::default()).await;
    let mut page = open(addr).await;
    let told = json!({
        "check": "idle",
        "available": {
            "version": "0.2.0",
            "notes": { "en": "- <b>Faster</b> decoding", "uk": "- Швидше декодування" },
            "way": "install",
            "file": {
                "name": "ft-station-windows-x86_64-setup.exe",
                "address": format!("{releases}/download/v0.2.0/ft-station-windows-x86_64-setup.exe"),
                "size": 12_345_678,
            },
            "page": format!("{releases}/tag/v0.2.0"),
        },
        "step": null,
        "failed": null,
    });
    assert_eq!(next_json(&mut page).await["view"]["update"], told);

    // How an update goes, and why it did not.
    let mut say = async |status: UpdateStatus| {
        hub.publish(&EngineEvent::Update(status));
        next_json(&mut page).await
    };
    let (done, total) = (1 << 20, 12_345_678);
    let step = UpdateStep::Downloading { done, total };
    let going = say(UpdateStatus {
        step: Some(step),
        ..offered.clone()
    })
    .await;
    assert_eq!(
        going["update"]["step"],
        json!({ "downloading": { "done": 1 << 20, "total": 12_345_678 } })
    );
    assert_eq!(going["update"]["available"], told["available"]);
    let refused = say(UpdateStatus {
        failed: Some(UpdateFailure::TxEnabled),
        ..offered.clone()
    })
    .await;
    assert_eq!(refused["update"]["failed"], "tx_enabled");
    assert_eq!(refused["update"]["step"], Value::Null);
    // "Check now" with nothing newer: no notice, and the answer.
    let newest = say(UpdateStatus {
        check: UpdateCheck::Newest,
        ..UpdateStatus::default()
    })
    .await;
    assert_eq!(
        newest,
        json!({ "update": { "check": "newest", "available": null, "step": null, "failed": null } })
    );
    // The installer runs: the application is closing.
    hub.publish(&EngineEvent::Quit);
    assert_eq!(next_json(&mut page).await, json!("quit"));

    // The page's three words for it. The fourth is refused, and its refusal is the answer that
    // the three before it have been read.
    for word in [
        "check_update",
        "install_update",
        "dismiss_update",
        "shutdown",
    ] {
        page.send(Message::text(json!(word).to_string()))
            .await
            .unwrap();
    }
    let refusal = next_json(&mut page).await;
    assert_eq!(refusal["notice"]["level"], "error", "{refusal}");
    assert_eq!(
        commands.try_iter().collect::<Vec<_>>(),
        [
            EngineCommand::CheckUpdate,
            EngineCommand::InstallUpdate,
            EngineCommand::DismissUpdate,
        ]
    );
}

/// The page's sentences in the language `lang`: its part of the script's `STRINGS`.
fn sentences(lang: &str) -> &'static str {
    let script = include_str!("../web/app.js");
    let from = script
        .find(&format!("\n  {lang}: {{\n"))
        .unwrap_or_else(|| panic!("no {lang} in the script"));
    let rest = &script[from..];
    &rest[..rest.find("\n  },\n").expect("the end of a language")]
}

/// Whatever the engine can say of an update, the page has a sentence for, in each of its nine
/// languages: the script looks it up by the word the engine says it with.
#[test]
fn the_page_has_a_sentence_for_all_the_engine_says_of_an_update() {
    // The word a value goes to the page as: its own, or the name of what it holds.
    let word = |v: Value| match v {
        Value::String(word) => word,
        Value::Object(held) => held.keys().next().cloned().expect("a name"),
        other => panic!("{other}"),
    };
    let checks = [
        UpdateCheck::Asking,
        UpdateCheck::Newest,
        UpdateCheck::NoAnswer,
    ]
    .map(|c| format!("update_check_{}", word(json!(c))));
    let steps = [
        UpdateStep::Downloading { done: 0, total: 0 },
        UpdateStep::Verifying,
        UpdateStep::Installing,
    ]
    .map(|s| format!("update_step_{}", word(json!(s))));
    let failures = [
        UpdateFailure::TxEnabled,
        UpdateFailure::Transmitting,
        UpdateFailure::Tuning,
        UpdateFailure::TestPtt,
        UpdateFailure::Qso,
        UpdateFailure::Lotw,
        UpdateFailure::Download,
        UpdateFailure::Mismatch,
        UpdateFailure::Disk,
        UpdateFailure::Launch,
    ]
    .map(|f| format!("update_failed_{}", word(json!(f))));
    // "Update" is the word for the way that needs none.
    let ways = [Way::System, Way::Unpacked, Way::Arguments, Way::NoFile]
        .map(|w| format!("update_way_{}", word(json!(w))));
    let keys: Vec<&String> = checks
        .iter()
        .chain(&steps)
        .chain(&failures)
        .chain(&ways)
        .collect();
    assert_eq!(keys.len(), 20);
    assert!(keys.contains(&&"update_step_downloading".to_string()));
    assert!(keys.contains(&&"update_failed_tx_enabled".to_string()));
    for lang in ["en", "uk", "es", "it", "ja", "de", "fr", "pl", "nl"] {
        let said = sentences(lang);
        for key in &keys {
            assert!(said.contains(&format!("    {key}: ")), "{lang}: {key}");
        }
    }
}

/// What is new in a release is its author's text and reaches the page from outside: the script
/// has no way of writing anything as HTML.
#[test]
fn the_page_writes_what_it_is_told_as_text() {
    let script = concat!(
        include_str!("../web/app.js"),
        include_str!("../web/logbook.js")
    );
    for html in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "DOMParser",
        "createContextualFragment",
        "srcdoc",
    ] {
        assert!(!script.contains(html), "{html}");
    }
}

/// A page of another site open in the same browser cannot connect, nor can one that reaches the
/// program by a name pointed at this machine; the program's own page can.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_programs_own_page_connects() {
    let hub = Hub::new(|_| {});
    let addr = serve(
        hub,
        Access {
            names: vec!["shack-pi".into()],
        },
    )
    .await;
    let request = |header: &'static str, value: String| {
        let mut r = format!("ws://{addr}/ws").into_client_request().unwrap();
        r.headers_mut()
            .insert(header, HeaderValue::from_str(&value).unwrap());
        r
    };
    for (header, value) in [
        ("Origin", "http://evil.example".to_string()),
        ("Origin", format!("http://localhost:{}", addr.port() + 1)),
        ("Host", format!("evil.example:{}", addr.port())),
    ] {
        match connect_async(request(header, value.clone())).await {
            Err(tungstenite::Error::Http(r)) => assert_eq!(r.status(), 403, "{value}"),
            other => panic!("{header}: {value}: {:?}", other.map(|_| ())),
        }
    }
    for (header, value) in [
        ("Origin", format!("http://{addr}")),
        ("Host", format!("shack-pi:{}", addr.port())),
    ] {
        let (mut page, _) = connect_async(request(header, value)).await.unwrap();
        assert!(next_json(&mut page).await.get("view").is_some());
    }
}

/// The page is served as far as it is open: to this machine alone until it is opened to the
/// local network, never to an address beyond that network, and a page open from the network is
/// closed when the network is closed to it.
#[tokio::test(flavor = "multi_thread")]
async fn the_page_is_served_as_far_as_it_is_open() {
    let hub = Hub::new(|_| {});
    let near = serve_as_from(hub.clone(), "192.168.2.40:50000").await;
    let far = serve_as_from(hub.clone(), "203.0.113.5:50000").await;
    let own = serve(hub.clone(), Access::default()).await;
    let refused = |addr: SocketAddr| async move {
        match connect_async(format!("ws://{addr}/ws")).await {
            Err(tungstenite::Error::Http(r)) => assert_eq!(r.status(), 403),
            other => panic!("{addr}: {:?}", other.map(|_| ())),
        }
    };

    assert_eq!(
        [status(own).await, status(near).await, status(far).await],
        [200, 403, 403]
    );
    refused(near).await;

    hub.set_reach(Reach::LocalNetwork);
    assert_eq!(
        [status(own).await, status(near).await, status(far).await],
        [200, 200, 403]
    );
    refused(far).await;
    let mut from_network = open(near).await;
    let mut from_here = open(own).await;
    assert!(next_json(&mut from_network).await.get("view").is_some());
    assert!(next_json(&mut from_here).await.get("view").is_some());

    hub.set_reach(Reach::Machine);
    let end = tokio::time::timeout(Duration::from_secs(20), from_network.next()).await;
    match end.expect("the page closed in time") {
        None | Some(Err(_) | Ok(Message::Close(_))) => {}
        Some(Ok(other)) => panic!("{other:?}"),
    }
    assert_eq!(status(near).await, 403);
    // The page on this machine goes on.
    hub.publish(&EngineEvent::Hidden(2));
    assert_eq!(next_json(&mut from_here).await, json!({ "hidden": 2 }));

    // The address the operator named with `--listen` is served to whoever reaches it.
    hub.set_reach(Reach::Anywhere);
    assert_eq!([status(near).await, status(far).await], [200, 200]);
}

/// The setting moves the page from this machine's own address to every address of the machine
/// and back, on the same port, and says so; a page open on this machine stays open through it.
#[tokio::test(flavor = "multi_thread")]
async fn the_setting_opens_the_page_to_the_local_network_and_closes_it() {
    let hub = Hub::new(|_| {});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let own = SocketAddr::from(([127, 0, 0, 1], port));
    // This machine as its network sees it, when it is on one.
    let network = lan_address().map(|ip| SocketAddr::from((ip, port)));
    let (setting, lan) = tokio::sync::watch::channel(false);
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(serve_by_setting(
        listener,
        hub.clone(),
        Access::default(),
        lan,
        move |level, text| {
            let _ = tell.send((level, text));
        },
    ));
    let mut said = async || {
        tokio::time::timeout(Duration::from_secs(20), told.recv())
            .await
            .expect("told in time")
            .expect("the server running")
    };

    let mut page = open(own).await;
    assert!(next_json(&mut page).await.get("view").is_some());
    if let Some(network) = network {
        assert!(TcpStream::connect(network).await.is_err(), "{network}");
    }

    setting.send(true).unwrap();
    let (level, text) = said().await;
    assert_eq!(level, Level::Info);
    match network {
        Some(network) => {
            assert!(text.contains(&format!("http://{network}/")), "{text}");
            assert_eq!(status(network).await, 200);
        }
        None => assert!(text.contains(&format!("on port {port}")), "{text}"),
    }
    assert!(text.contains("controls the station"), "{text}");
    assert_eq!(hub.reach(), Reach::LocalNetwork, "and no further");
    assert_eq!(status(own).await, 200);
    hub.publish(&EngineEvent::Hidden(1));
    assert_eq!(next_json(&mut page).await, json!({ "hidden": 1 }));

    setting.send(false).unwrap();
    assert_eq!(
        said().await,
        (
            Level::Info,
            "The page is served to this machine only".to_string()
        )
    );
    if let Some(network) = network {
        assert!(TcpStream::connect(network).await.is_err(), "{network}");
    }
    assert_eq!(hub.reach(), Reach::Machine);
    assert_eq!(status(own).await, 200);
    hub.publish(&EngineEvent::Hidden(2));
    assert_eq!(next_json(&mut page).await, json!({ "hidden": 2 }));
}

/// The window's build serves its page to the local network while the setting is on, and to no
/// one while it is off, this machine neither: its own interface is the window. A page open when
/// the setting is turned off is closed.
#[tokio::test(flavor = "multi_thread")]
async fn the_window_serves_its_page_while_the_setting_is_on() {
    let hub = Hub::new(|_| {});
    // A port that was free a moment ago.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let own = SocketAddr::from(([127, 0, 0, 1], port));
    let network = lan_address().map(|ip| SocketAddr::from((ip, port)));
    let (setting, lan) = tokio::sync::watch::channel(false);
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(serve_to_network_by_setting(
        port,
        hub.clone(),
        Access::default(),
        lan,
        move |level, text| {
            let _ = tell.send((level, text));
        },
    ));
    let mut said = async || {
        tokio::time::timeout(Duration::from_secs(20), told.recv())
            .await
            .expect("told in time")
            .expect("the server running")
    };
    assert!(TcpStream::connect(own).await.is_err(), "served while off");

    setting.send(true).unwrap();
    let (level, text) = said().await;
    assert_eq!(level, Level::Info);
    match network {
        Some(network) => {
            assert!(text.contains(&format!("http://{network}/")), "{text}");
            assert_eq!(status(network).await, 200);
        }
        None => assert!(text.contains(&format!("on port {port}")), "{text}"),
    }
    assert!(text.contains("controls the station"), "{text}");
    assert_eq!(hub.reach(), Reach::LocalNetwork, "and no further");
    assert_eq!(status(own).await, 200);
    let mut page = open(own).await;
    assert!(next_json(&mut page).await.get("view").is_some());

    setting.send(false).unwrap();
    let (level, text) = said().await;
    assert_eq!(
        (level, text.as_str()),
        (Level::Info, "The page is served to no one")
    );
    let end = tokio::time::timeout(Duration::from_secs(20), page.next()).await;
    match end.expect("the page closed in time") {
        None | Some(Err(_) | Ok(Message::Close(_))) => {}
        Some(Ok(other)) => panic!("{other:?}"),
    }
    assert_eq!(hub.reach(), Reach::Nobody);
    assert!(TcpStream::connect(own).await.is_err(), "served once off");
}

/// When the address for the network is another program's, the page stays on this machine and
/// says why; it is opened once the address is free. Linux, where a listener on one address of
/// a port keeps every address of that port from another; a machine on no network has nothing
/// to try.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_cannot_be_opened_to_the_network_stays_on_this_machine() {
    let Some(ip) = lan_address() else { return };
    let hub = Hub::new(|_| {});
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let own = SocketAddr::from(([127, 0, 0, 1], port));
    let taken = std::net::TcpListener::bind((ip, port)).unwrap();
    let (setting, lan) = tokio::sync::watch::channel(true);
    let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(serve_by_setting(
        listener,
        hub,
        Access::default(),
        lan,
        move |level, text| {
            let _ = tell.send((level, text));
        },
    ));
    let mut said = async || {
        tokio::time::timeout(Duration::from_secs(20), told.recv())
            .await
            .expect("told in time")
            .expect("the server running")
    };

    let (level, text) = said().await;
    assert_eq!(level, Level::Error);
    let start = format!("The page is not open to the local network: 0.0.0.0:{port}: ");
    assert!(text.starts_with(&start), "{text}");
    assert_eq!(status(own).await, 200);

    drop(taken);
    setting.send(false).unwrap();
    setting.send(true).unwrap();
    let (level, text) = said().await;
    assert_eq!(level, Level::Info);
    assert!(text.contains(&format!("http://{ip}:{port}/")), "{text}");
    assert_eq!(status(SocketAddr::from((ip, port))).await, 200);
    assert_eq!(status(own).await, 200);
}

/// The page, its script and its style come from the program itself, and the page says it may be
/// put in no frame.
#[tokio::test(flavor = "multi_thread")]
async fn the_page_is_served_with_its_policy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = serve(Hub::new(|_| {}), Access::default()).await;
    let mut bodies = std::collections::HashMap::new();
    for (path, kind) in [
        ("/", "text/html"),
        ("/app.js", "text/javascript"),
        ("/logbook.html", "text/html"),
        ("/logbook.js", "text/javascript"),
        ("/style.css", "text/css"),
        ("/palettes.json", "application/json"),
        ("/highlighting.json", "application/json"),
        ("/flags.png", "image/png"),
        ("/flags.css", "text/css"),
        ("/author.png", "image/png"),
    ] {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        s.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        s.read_to_end(&mut answer).await.unwrap();
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&answer[..end]).to_ascii_lowercase();
        assert!(head.starts_with("http/1.1 200"), "{path}: {head}");
        assert!(head.contains(&format!("content-type: {kind}")), "{head}");
        // The policy word for word: whatever loosens it has to change this line as well.
        let policy = "content-security-policy: default-src 'self'; img-src 'self' data:; \
                      connect-src 'self'; base-uri 'none'; form-action 'none'; \
                      frame-ancestors 'none'";
        assert!(head.lines().any(|line| line == policy), "{head}");
        bodies.insert(path, answer[end + 4..].to_vec());
    }
    // The flags, and where each of them is: Ukraine's in the row of `u`, the column of `a`.
    assert_eq!(bodies["/flags.png"], fts_engine::flags::PICTURE);
    assert_eq!(
        bodies["/author.png"],
        include_bytes!("../../../assets/author.png")
    );
    let css = String::from_utf8(bodies["/flags.css"].clone()).unwrap();
    assert!(
        css.contains(
            ".flag-ua { background-position: calc(-0 * var(--flag-width)) \
             calc(-20 * var(--flag-height)); }"
        ),
        "{css}"
    );
    assert_eq!(css.lines().count(), fts_engine::flags::names().len());
}

/// Recordings played by the real engine reach the page, both waves of decodes, and a page that
/// opens afterwards finds them in its view.
#[tokio::test(flavor = "multi_thread")]
async fn recordings_played_by_the_engine_reach_every_page() {
    let dir = std::env::temp_dir().join(format!("ft-station-web-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut settings = Settings::default();
    settings.udp.enabled = false;
    settings.site.enabled = false;
    // The quick fast phase leaves messages to the background wave in every recording. At full
    // depth these three have none left for it: the one the background alone decoded,
    // `<...> DF1XG JO53` in the last of them, is sent a second time there and is found sent
    // again, in the fast wave.
    settings.decoding.depth = Depth::Quick;
    fts_engine::settings::save(&dir, &settings, "").unwrap();
    let (engine, events) = Engine::start(Options {
        config_dir: Some(dir.clone()),
        ..Options::default()
    })
    .unwrap();
    let hub = Hub::new({
        let sender = engine.sender();
        move |c| {
            sender.send(c);
        }
    });
    let pump = std::thread::spawn({
        let hub = hub.clone();
        move || {
            while let Some(e) = events.recv() {
                let stopped = e == EngineEvent::Stopped;
                hub.publish(&e);
                if stopped {
                    break;
                }
            }
        }
    });
    let addr = serve(hub, Access::default()).await;
    let mut page = open(addr).await;
    assert!(next_json(&mut page).await.get("view").is_some());

    let files: Vec<PathBuf> = [
        "191111_110630.wav",
        "191111_110645.wav",
        "191111_110700.wav",
    ]
    .iter()
    .map(|f| std::fs::canonicalize(PathBuf::from("../../testdata/ft8/ft8_lib").join(f)).unwrap())
    .collect();
    let play = json!({ "playback": { "files": files, "realtime": false } });
    page.send(Message::text(play.to_string())).await.unwrap();
    let mut decodes = Vec::new();
    let mut listening = Vec::new();
    loop {
        let v = next_json(&mut page).await;
        if v == json!("playback_done") {
            break;
        }
        if let Some(d) = v.get("decode") {
            decodes.push(d.clone());
        }
        if let Some(l) = v.get("listening") {
            listening.push(l.clone());
        }
    }
    let waves: Vec<_> = decodes.iter().map(|d| d["wave"].clone()).collect();
    assert!(waves.contains(&json!("fast")) && waves.contains(&json!("background")));
    assert!(decodes.len() >= 10, "{decodes:?}");
    assert_eq!(listening, [json!("recordings"), json!("off")]);

    let mut late = open(addr).await;
    let view = next_json(&mut late).await;
    let kept = view["view"]["band_activity"].as_array().unwrap();
    assert_eq!(kept.len(), decodes.len());
    assert_eq!(kept.last(), decodes.last());
    assert_eq!(view["view"]["listening"], "off");

    drop(engine);
    pump.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The engine is told how many pages are connected by the server's own count of them: one more
/// with each page that is let in, one less with each that goes, and nothing for a connection
/// that was refused or for anything a page says.
#[tokio::test(flavor = "multi_thread")]
async fn the_pages_connected_are_counted_by_the_server_itself() {
    let (tx, counts) = std::sync::mpsc::channel();
    let (commands_tx, commands) = std::sync::mpsc::channel();
    let hub = Hub::counting(
        move |c| {
            let _ = commands_tx.send(c);
        },
        move |pages| {
            let _ = tx.send(pages);
        },
    );
    let addr = serve(hub.clone(), Access::default()).await;
    let counted = || {
        counts
            .recv_timeout(Duration::from_secs(60))
            .expect("a count")
    };
    assert_eq!(hub.pages(), 0);

    // A page of another site is refused before it is a page of the program's.
    let mut foreign = format!("ws://{addr}/ws").into_client_request().unwrap();
    foreign
        .headers_mut()
        .insert("Origin", HeaderValue::from_static("https://uahamaward.com"));
    assert!(connect_async(foreign).await.is_err());

    let mut first = open(addr).await;
    assert!(next_json(&mut first).await.get("view").is_some());
    assert_eq!(counted(), 1);
    let mut second = open(addr).await;
    assert!(next_json(&mut second).await.get("view").is_some());
    assert_eq!(counted(), 2);

    // A page cannot say how many there are: what it sends is a command or nothing.
    for said in [json!({"interfaces": 0}), json!("interfaces"), json!(0)] {
        second.send(Message::text(said.to_string())).await.unwrap();
        assert_eq!(next_json(&mut second).await["notice"]["level"], "error");
    }
    assert!(commands.try_recv().is_err());
    assert_eq!(hub.pages(), 2);

    drop(first);
    assert_eq!(counted(), 1);
    second.close(None).await.unwrap();
    assert_eq!(counted(), 0);
    assert!(
        counts.try_recv().is_err(),
        "the refused one was never counted"
    );
    assert_eq!(hub.pages(), 0);

    // A page that is closed because the network was closed to it goes from the count too.
    let lan = serve_as_from(hub.clone(), "192.168.2.40:50000").await;
    hub.set_reach(Reach::LocalNetwork);
    let mut far = open(lan).await;
    assert!(next_json(&mut far).await.get("view").is_some());
    assert_eq!(counted(), 1);
    hub.set_reach(Reach::Machine);
    assert_eq!(counted(), 0);
}

/// A page that takes nothing of what it is sent, as one whose device has left the network, is
/// given up after a while: it is not an interface the operator can be asked on.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_reads_nothing_leaves_the_count() {
    let (tx, counts) = std::sync::mpsc::channel();
    let hub = Hub::counting(
        |_| {},
        move |pages| {
            let _ = tx.send(pages);
        },
    );
    let addr = serve(hub.clone(), Access::default()).await;
    let silent = open(addr).await;
    let counted = || counts.recv_timeout(Duration::from_secs(60)).ok();
    assert_eq!(counted(), Some(1));
    // More than the sockets between the two hold.
    let long = EngineEvent::Notice(Notice {
        level: Level::Info,
        text: "x".repeat(1 << 20),
    });
    for _ in 0..32 {
        hub.publish(&long);
    }
    assert_eq!(counted(), Some(0));
    drop(silent);
}

/// A question the engine holds, with everything a question can show.
fn question() -> Question {
    let at = UtcTime::from_unix;
    Question {
        request: "r1".into(),
        station: "UR3PKI".into(),
        location: "Home".into(),
        count: 12,
        first: at(1_797_761_700),
        last: at(1_797_934_500),
        modes: vec![("FT8".into(), 9), ("CW".into(), 3)],
        in_lotw: 4,
        other_time: 1,
        signed_before: 2,
        refused: 1,
        near: 7,
        near_shown: vec![Near {
            call: "DL1ABC".into(),
            logged: Seen {
                band: "20m".into(),
                mode: "FT8".into(),
                at: at(1_797_761_700),
            },
            held: Seen {
                band: "20m".into(),
                mode: "FT4".into(),
                at: at(1_797_765_300),
            },
        }],
        compared: Compared::Yes,
        test_only: false,
    }
}

/// LoTW as the engine shows it while it asks.
fn asking() -> LotwStatus {
    LotwStatus {
        test_only: false,
        tqsl_path: Some("/usr/bin/tqsl".into()),
        tqsl: Install {
            version: Some("2.8.7".into()),
            locations: vec![Location {
                name: "Home".into(),
                call: "UR3PKI".into(),
                choice: Choice::Named,
            }],
        },
        password: Some(Kept::System),
        login_check: Some(LoginCheck::Accepted),
        run: Some(LotwRun {
            request: "r1".into(),
            station: Some("UR3PKI".into()),
            stage: Some(Stage::Confirm),
            done: 0,
            total: 12,
        }),
        question: Some(question()),
        last: None,
        ..LotwStatus::default()
    }
}

/// The question before an upload is the engine's, so every page has it: one that is open when
/// it is asked, and one that opens afterwards. Either answers it, with the question's own id,
/// and when it is answered it is gone from both. What the LoTW tab asks goes to the engine too.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_asked_the_question_the_engine_holds_and_its_answer_reaches_the_engine() {
    let (tx, commands) = std::sync::mpsc::channel();
    let hub = Hub::new(move |c| {
        let _ = tx.send(c);
    });
    hub.publish(&EngineEvent::Started {
        version: "0.1.0".into(),
        settings: Settings::default(),
        config_dir: "/config".into(),
    });
    let addr = serve(hub.clone(), Access::default()).await;
    let mut early = open(addr).await;
    assert_eq!(
        next_json(&mut early).await["view"]["lotw"]["question"],
        json!(null)
    );

    hub.publish(&EngineEvent::Lotw(asking()));
    let asked = next_json(&mut early).await;
    let mut late = open(addr).await;
    let view = next_json(&mut late).await;
    assert_eq!(view["view"]["lotw"], asked["lotw"], "the same to both");
    // What the page reads of it, as it reads it.
    let lotw = &asked["lotw"];
    assert_eq!(lotw["tqsl"]["version"], "2.8.7");
    assert_eq!(lotw["tqsl"]["usable"], true);
    assert_eq!(
        lotw["tqsl"]["locations"],
        json!([{"name": "Home", "call": "UR3PKI", "choice": "named"}])
    );
    assert_eq!(lotw["password"], "system");
    assert_eq!(lotw["login_check"], "accepted");
    // The engine's own numbers, which the page's sentences name.
    assert_eq!(lotw["limits"]["quiet_batch"], QUIET_BATCH);
    assert_eq!(
        lotw["run"],
        json!({"request": "r1", "station": "UR3PKI", "stage": "confirm", "done": 0, "total": 12})
    );
    assert_eq!(
        lotw["question"],
        json!({
            "request": "r1", "station": "UR3PKI", "location": "Home", "count": 12,
            "first": 1_797_761_700, "last": 1_797_934_500,
            "modes": [["FT8", 9], ["CW", 3]],
            "in_lotw": 4, "other_time": 1, "signed_before": 2, "refused": 1,
            "near": 7,
            "near_shown": [{
                "call": "DL1ABC",
                "logged": {"band": "20m", "mode": "FT8", "at": 1_797_761_700},
                "held": {"band": "20m", "mode": "FT4", "at": 1_797_765_300},
            }],
            "compared": "yes", "test_only": false,
        })
    );

    let answer = |answer: Value| json!({"lotw_answer": {"request": "r1", "answer": answer}});
    let sent = [
        (answer(json!("cancel")), Answer::Cancel),
        (
            answer(json!({"send": {"quiet": true}})),
            Answer::Send { quiet: true },
        ),
    ];
    for (page, (said, answer)) in [&mut late, &mut early].into_iter().zip(sent) {
        page.send(Message::text(said.to_string())).await.unwrap();
        let got = commands.recv_timeout(Duration::from_secs(60)).unwrap();
        let request = "r1".to_string();
        assert_eq!(got, EngineCommand::LotwAnswer(Reply { request, answer }));
    }
    for (said, command) in [
        (json!("lotw_stop"), EngineCommand::LotwStop),
        (json!("lotw_find_tqsl"), EngineCommand::LotwFindTqsl),
        (json!("lotw_check_login"), EngineCommand::LotwCheckLogin),
        (
            json!({"lotw_password": "s3cret"}),
            EngineCommand::LotwPassword(Password::new("s3cret")),
        ),
    ] {
        early.send(Message::text(said.to_string())).await.unwrap();
        let got = commands.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(got, command);
    }

    // Answered: the engine holds no question, and no page does.
    hub.publish(&EngineEvent::Lotw(LotwStatus {
        question: None,
        ..asking()
    }));
    for page in [&mut early, &mut late] {
        assert_eq!(next_json(page).await["lotw"]["question"], json!(null));
    }
    let mut later = open(addr).await;
    let view = next_json(&mut later).await;
    assert_eq!(view["view"]["lotw"]["question"], json!(null));
}

/// The web build over the real engine and the site's own WebSocket: a page of the site is
/// offered LoTW from the first page of the program's that connects to the last that goes, since
/// a page is where this build asks the operator before an upload. And the LoTW password goes
/// one way: a page sends it, and no event and no view carries it back.
#[tokio::test(flavor = "multi_thread")]
async fn lotw_is_offered_to_the_site_while_a_page_of_the_program_is_connected() {
    let dir = std::env::temp_dir().join(format!("ft-station-web-lotw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut settings = Settings::default();
    settings.udp.enabled = false;
    settings.site.enabled = true;
    settings.site.port = 0;
    fts_engine::settings::save(&dir, &settings, "").unwrap();
    // The default of the LoTW options reaches for nothing of this computer: no TQSL, no
    // password store, LoTW's address never asked.
    let (engine, events) = Engine::start(Options {
        config_dir: Some(dir.clone()),
        ..Options::default()
    })
    .unwrap();
    let hub = Hub::counting(
        {
            let sender = engine.sender();
            move |c| {
                sender.send(c);
            }
        },
        {
            let sender = engine.sender();
            move |pages| {
                sender.interfaces(pages);
            }
        },
    );
    let (port_tx, port) = std::sync::mpsc::channel();
    let pump = std::thread::spawn({
        let hub = hub.clone();
        move || {
            while let Some(e) = events.recv() {
                let stopped = e == EngineEvent::Stopped;
                if let EngineEvent::Site(site) = &e
                    && let Some(port) = site.port
                {
                    let _ = port_tx.send(port);
                }
                hub.publish(&e);
                if stopped {
                    break;
                }
            }
        }
    });
    let addr = serve(hub, Access::default()).await;
    let port = port.recv_timeout(Duration::from_secs(120)).unwrap();

    // The site's page, as a browser opens it from the site.
    let mut request = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Origin", HeaderValue::from_static("https://uahamaward.com"));
    let (mut site, _) = connect_async(request).await.unwrap();
    let hello = next_json(&mut site).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["info"].get("lotw"), None, "no page: no offer");

    let offered = json!({"tqsl": null, "stations": [], "login": false});
    let mut page = open(addr).await;
    let view = next_json(&mut page).await;
    assert_eq!(view["view"]["lotw"]["question"], json!(null));
    let status = next_json(&mut site).await;
    assert_eq!(
        (&status["type"], &status["lotw"]),
        (&json!("lotw_status"), &offered)
    );

    // The password, after its login: it is kept, and the pages are told only where.
    let mut settings = settings.clone();
    settings.lotw.login = "ur3pki".into();
    let secret = "s3cret-пароль";
    for said in [
        json!({"settings": settings}),
        json!({"lotw_password": secret}),
    ] {
        page.send(Message::text(said.to_string())).await.unwrap();
    }
    let mut frames = vec![view.to_string()];
    loop {
        let frame = next_json(&mut page).await;
        let kept = frame["lotw"]["password"] == "memory";
        frames.push(frame.to_string());
        if kept {
            break;
        }
    }
    // The site's page is told a login is there, and no more than that.
    loop {
        let status = next_json(&mut site).await;
        assert_eq!(status["type"], "lotw_status", "{status}");
        frames.push(status.to_string());
        if status["lotw"]["login"] == true {
            break;
        }
    }
    let mut second = open(addr).await;
    let view = next_json(&mut second).await;
    assert_eq!(view["view"]["lotw"]["password"], "memory");
    assert_eq!(view["view"]["settings"]["lotw"]["login"], "ur3pki");
    frames.push(view.to_string());
    for frame in &frames {
        assert!(
            !frame.contains("s3cret") && !frame.contains("пароль"),
            "{frame}"
        );
    }

    // One page of two goes: the offer stands. The last goes: it is withdrawn.
    drop(page);
    second.close(None).await.unwrap();
    let status = next_json(&mut site).await;
    assert_eq!(status, {
        let mut withdrawn = json!({"type": "lotw_status", "lotw": null});
        withdrawn["timestamp"] = status["timestamp"].clone();
        withdrawn
    });
    let mut again = open(addr).await;
    assert!(next_json(&mut again).await.get("view").is_some());
    let status = next_json(&mut site).await;
    assert_eq!(status["type"], "lotw_status");
    assert_eq!(status["lotw"]["login"], true, "{status}");

    drop(engine);
    pump.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
