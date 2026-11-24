//! The reference vectors of `packages/user-agent/tests`, natively:
//! `BrowserDetectionTest.php`, `PlatformDetectionTest.php`,
//! `BotDetectorTest.php` and the profiles of `MatomoCompatibilityTest.php`.

use utopia_user_agent::{Text, UserAgent};

fn s<'a>(value: &'a Option<Text<'_>>) -> Option<&'a str> {
    value.as_deref().map(|v| std::str::from_utf8(v).expect("UTF-8"))
}

/// `BrowserDetectionTest::browsers()`: user agent, code, name, engine,
/// version, engine version.
#[test]
fn browsers() {
    let cases: &[(&str, &str, &str, &str, &str, Option<&str>)] = &[
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 Edg/126.0.0.0",
            "PS",
            "Microsoft Edge",
            "Blink",
            "126.0",
            Some("124.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 OPR/110.0.0.0",
            "OP",
            "Opera",
            "Blink",
            "110.0",
            Some("124.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/25.0 Chrome/121.0.0.0 Mobile Safari/537.36",
            "SB",
            "Samsung Browser",
            "Blink",
            "25.0",
            Some("121.0.0.0"),
        ),
        (
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/126.0.6478.54 Mobile/15E148 Safari/604.1",
            "CI",
            "Chrome Mobile iOS",
            "WebKit",
            "126.0",
            Some("605.1.15"),
        ),
        (
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/127.0 Mobile/15E148 Safari/605.1.15",
            "F1",
            "Firefox Mobile iOS",
            "WebKit",
            "127.0",
            Some("605.1.15"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 13; Pixel 6 Build/TQ3A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/120.0.0.0 Mobile Safari/537.36",
            "CV",
            "Chrome Webview",
            "Blink",
            "120.0",
            Some("120.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Windows NT 6.1; Trident/7.0; rv:11.0) like Gecko",
            "IE",
            "Internet Explorer",
            "Trident",
            "11.0",
            Some("7.0"),
        ),
        (
            "Opera/9.80 (Android; Opera Mini/36.2.2254/191.249; U; en) Presto/2.12.423 Version/12.16",
            "OI",
            "Opera Mini",
            "Presto",
            "36.2",
            Some("2.12.423"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 10; VOG-L29) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/104.0.0.0 Mobile Safari/537.36 OPR/64.3.3282.60839",
            "OM",
            "Opera Mobile",
            "Blink",
            "64.3",
            Some("104.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 Brave/120",
            "BR",
            "Brave",
            "Blink",
            "120",
            Some("120.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/117.0.0.0 Safari/537.36 Vivaldi/6.2",
            "VI",
            "Vivaldi",
            "Blink",
            "6.2",
            Some("117.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.0.0 YaBrowser/23.7.1.1140 Safari/537.36",
            "YA",
            "Yandex Browser",
            "Blink",
            "23.7",
            Some("114.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Linux; U; Android 11; en-US; SM-M317F Build/RP1A.200720.012) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/100.0.4896.127 UCBrowser/15.5.0.1395 Mobile Safari/537.36",
            "UC",
            "UC Browser",
            "Blink",
            "15.5",
            Some("100.0.4896.127"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 13; SM-G991B) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/116.0.0.0 Mobile DuckDuckGo/5 Safari/537.36",
            "DD",
            "DuckDuckGo Privacy Browser",
            "Blink",
            "5",
            Some("116.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Linux; U; Android 12; zh-cn; RMX3350 Build/SKQ1.211019.001) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/107.0.5304.105 MQQBrowser/13.6 Mobile Safari/537.36",
            "QQ",
            "QQ Browser",
            "Blink",
            "13.6",
            Some("107.0.5304.105"),
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) coc_coc_browser/112.0.174 Chrome/106.0.5249.174 Safari/537.36",
            "CC",
            "Coc Coc",
            "Blink",
            "112.0",
            Some("106.0.5249.174"),
        ),
        (
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/116.0.0.0 Whale/3.23.214.9 Safari/537.36",
            "WH",
            "Whale Browser",
            "Blink",
            "3.23",
            Some("116.0.0.0"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 10; ELS-NX9; HMSCore 6.6.0.311) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/99.0.4844.88 HuaweiBrowser/13.0.5.303 Mobile Safari/537.36",
            "HU",
            "Huawei Browser Mobile",
            "Blink",
            "13.0",
            Some("99.0.4844.88"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 9; KFMAWI) AppleWebKit/537.36 (KHTML, like Gecko) Silk/104.5.1 like Chrome/104.0.5112.105 Safari/537.36",
            "MS",
            "Mobile Silk",
            "Blink",
            "104.5",
            Some("104.0.5112.105"),
        ),
        (
            "Mozilla/5.0 (Linux; U; en-US) AppleWebKit/533.16 (KHTML, like Gecko) Version/5.0 Safari/533.16 Silk/3.13",
            "MS",
            "Mobile Silk",
            "WebKit",
            "3.13",
            Some("533.16"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 13; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/113.0.0.0 Mobile Safari/537.36 Focus/125.0",
            "FK",
            "Firefox Focus",
            "Blink",
            "125.0",
            Some("113.0.0.0"),
        ),
    ];
    for (agent, code, name, engine, version, engine_version) in cases {
        let ua = UserAgent::parse(agent);
        let client = ua.client();
        assert_eq!(s(&client.kind), Some("browser"), "{agent}");
        assert_eq!(s(&client.code), Some(*code), "{agent}");
        assert_eq!(s(&client.name), Some(*name), "{agent}");
        assert_eq!(s(&client.engine), Some(*engine), "{agent}");
        assert_eq!(s(&client.version), Some(*version), "{agent}");
        assert_eq!(s(&client.engine_version), *engine_version, "{agent}");
    }
}

/// `BrowserDetectionTest::libraries()`: user agent, name and version.
#[test]
fn libraries() {
    let cases: &[(&str, &str, &str)] = &[
        ("curl/8.7.1", "curl", "8.7"),
        ("GuzzleHttp/7.8", "Guzzle", "7.8"),
        ("Go-http-client/2.0", "Go-http-client", "2.0"),
        ("Java/17.0.2", "Java", "17.0"),
        ("axios/1.6.2", "Axios", "1.6"),
        ("node-fetch/1.0 (+https://github.com/bitinn/node-fetch)", "Node Fetch", "1.0"),
        ("Python/3.11 aiohttp/3.9.1", "aiohttp", "3.9"),
        ("HTTPie/3.2.2", "HTTPie", "3.2"),
        ("Apache-HttpClient/4.5.13 (Java/1.8.0_292)", "Apache HTTP Client", "4.5"),
    ];
    for (agent, name, version) in cases {
        let ua = UserAgent::parse(agent);
        let client = ua.client();
        assert_eq!(s(&client.kind), Some("library"), "{agent}");
        assert_eq!(s(&client.name), Some(*name), "{agent}");
        assert_eq!(s(&client.version), Some(*version), "{agent}");
    }
}

/// `PlatformDetectionTest::platforms()`: user agent, OS code, OS name and
/// device type.
#[test]
fn platforms() {
    let cases: &[(&str, &str, &str, Option<&str>)] = &[
        (
            "Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 Chrome/101.0.0.0 Safari/537.36",
            "COS",
            "Chrome OS",
            Some("desktop"),
        ),
        (
            "Mozilla/5.0 (X11; Ubuntu; Linux x86_64; rv:120.0) Gecko/20100101 Firefox/120.0",
            "UBT",
            "Ubuntu",
            Some("desktop"),
        ),
        (
            "Mozilla/5.0 (Windows Phone 10.0; Android 6.0.1; Microsoft; Lumia 950 XL)",
            "WPH",
            "Windows Phone",
            Some("smartphone"),
        ),
        ("Mozilla/5.0 (SMART-TV; Linux; Tizen 6.0) AppleWebKit/537.36 TV Safari/537.36", "TIZ", "Tizen", Some("tv")),
        (
            "Mozilla/5.0 (iPad; CPU OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1",
            "IPA",
            "iPadOS",
            Some("tablet"),
        ),
        ("Mozilla/5.0 (Phone; OpenHarmony 5.0) ArkWeb/4.1.6.1 Mobile", "OHS", "OpenHarmony", None),
        (
            "Mozilla/5.0 (X11; Linux x86_64; rv:102.0) Gecko/20100101 Firefox/102.0 Debian/102.0",
            "DEB",
            "Debian",
            Some("desktop"),
        ),
        (
            "Mozilla/5.0 (X11; Fedora; Linux x86_64; rv:109.0) Gecko/20100101 Firefox/115.0",
            "FED",
            "Fedora",
            Some("desktop"),
        ),
        (
            "Mozilla/5.0 (X11; Linux x86_64; rv:120.0) Gecko/20100101 Firefox/120.0 Arch Linux",
            "ARL",
            "Arch Linux",
            Some("desktop"),
        ),
        (
            "Mozilla/5.0 (X11; Linux Mint; Linux x86_64; rv:109.0) Gecko/20100101 Firefox/115.0",
            "MIN",
            "Mint",
            Some("desktop"),
        ),
        (
            "Mozilla/5.0 (Linux; Android 9; KFMAWI) AppleWebKit/537.36 (KHTML, like Gecko) Silk/104.5.1 like Chrome/104.0.5112.105 Safari/537.36",
            "FIR",
            "Fire OS",
            Some("tablet"),
        ),
        (
            "Mozilla/5.0 (Web0S; Linux/SmartTV) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/79.0.3945.79 Safari/537.36 WebAppManager",
            "WOS",
            "webOS",
            Some("tv"),
        ),
        ("Mozilla/5.0 (Mobile; rv:78.0; Sailfish; Jolla) Gecko/78.0 Firefox/78.0", "SAF", "Sailfish OS", None),
    ];
    for (agent, code, name, kind) in cases {
        let ua = UserAgent::parse(agent);
        assert_eq!(s(&ua.operating_system().code), Some(*code), "{agent}");
        assert_eq!(s(&ua.operating_system().name), Some(*name), "{agent}");
        assert_eq!(s(&ua.device().kind), *kind, "{agent}");
    }
}

/// `PlatformDetectionTest::specialDevices()`: user agent, device type and brand.
#[test]
fn special_devices() {
    let cases: &[(&str, &str, &str)] = &[
        ("Mozilla/5.0 (Xbox One; Xbox One OS 10.0)", "console", "Microsoft"),
        ("Mozilla/5.0 (PlayStation 5/1.00)", "console", "Sony"),
        ("Mozilla/5.0 (Nintendo Switch; WifiWebAuthApplet)", "console", "Nintendo"),
        ("Mozilla/5.0 (Linux; U; en-US) AppleWebKit/533.16 Silk/3.13 Safari/533.16", "tablet", "Amazon"),
        ("Mozilla/5.0 (BB10; Touch) AppleWebKit/537.35 Mobile Safari/537.35", "smartphone", "BlackBerry"),
        (
            "Mozilla/5.0 (Linux; Android 13; RMX3630) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/116.0.0.0 Mobile Safari/537.36",
            "smartphone",
            "Realme",
        ),
        (
            "Mozilla/5.0 (Linux; Android 13; ASUS_AI2205) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/116.0.0.0 Mobile Safari/537.36",
            "smartphone",
            "Asus",
        ),
        (
            "Mozilla/5.0 (Linux; Android 12; TECNO KI5k) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/104.0.0.0 Mobile Safari/537.36",
            "smartphone",
            "Tecno",
        ),
        (
            "Mozilla/5.0 (Web0S; Linux/SmartTV) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/79.0.3945.79 Safari/537.36 WebAppManager",
            "tv",
            "LG",
        ),
        (
            "Mozilla/5.0 (Linux; Android 13; Honor 90 Build/HONORREA-N31) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/116.0.0.0 Mobile Safari/537.36",
            "smartphone",
            "Honor",
        ),
        (
            "Mozilla/5.0 (Linux; Android 12; HONOR WKG-LX9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/104.0.0.0 Mobile Safari/537.36",
            "smartphone",
            "Honor",
        ),
        (
            "Mozilla/5.0 (Linux; Android 13; SM-G991B Build/InHonorOfRelease) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/116.0.0.0 Mobile Safari/537.36",
            "smartphone",
            "Samsung",
        ),
    ];
    for (agent, kind, brand) in cases {
        let ua = UserAgent::parse(agent);
        let device = ua.device();
        assert_eq!(s(&device.kind), Some(*kind), "{agent}");
        assert_eq!(s(&device.brand), Some(*brand), "{agent}");
    }
}

/// The Matomo 6.4 compatibility profiles: the fields the reference test
/// compares for each profile, in its order.
#[test]
fn matomo_profiles() {
    struct Profile {
        agent: &'static str,
        os: (&'static str, &'static str, &'static str),
        client: (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str),
        device: (&'static str, Option<&'static str>, Option<&'static str>),
    }
    let profiles = [
        Profile {
            agent: "Mozilla/5.0 (Windows NT 6.1; Win64; x64; rv:47.0) Gecko/20100101 Firefox/47.0",
            os: ("WIN", "Windows", "7"),
            client: ("browser", "FF", "Firefox", "47.0", "Gecko", "47.0"),
            device: ("desktop", None, None),
        },
        Profile {
            agent: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1",
            os: ("IOS", "iOS", "17.4"),
            client: ("browser", "MF", "Mobile Safari", "17.4", "WebKit", "605.1.15"),
            device: ("smartphone", Some("Apple"), Some("iPhone")),
        },
        Profile {
            agent: "Mozilla/5.0 (Linux; Android 13; Pixel 7 Pro Build/TQ3A.230805.001) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36",
            os: ("AND", "Android", "13"),
            client: ("browser", "CM", "Chrome Mobile", "120.0", "Blink", "120.0.0.0"),
            device: ("smartphone", Some("Google"), Some("Pixel 7 Pro")),
        },
        Profile {
            agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
            os: ("MAC", "Mac", "10.15"),
            client: ("browser", "CH", "Chrome", "126.0", "Blink", "126.0.0.0"),
            device: ("desktop", Some("Apple"), None),
        },
        Profile {
            agent: "Mozilla/5.0 (iPad; CPU OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1",
            os: ("IPA", "iPadOS", "17.4"),
            client: ("browser", "MF", "Mobile Safari", "17.4", "WebKit", "605.1.15"),
            device: ("tablet", Some("Apple"), Some("iPad")),
        },
        Profile {
            agent: "Mozilla/5.0 (X11; Linux x86_64; rv:102.0) Gecko/20100101 Firefox/102.0 Debian/102.0",
            os: ("DEB", "Debian", "102.0"),
            client: ("browser", "FF", "Firefox", "102.0", "Gecko", "102.0"),
            device: ("desktop", None, None),
        },
        Profile {
            agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.0.0 YaBrowser/23.7.1.1140 Safari/537.36",
            os: ("WIN", "Windows", "10"),
            client: ("browser", "YA", "Yandex Browser", "23.7", "Blink", "114.0.0.0"),
            device: ("desktop", None, None),
        },
    ];
    for profile in profiles {
        let agent = profile.agent;
        let ua = UserAgent::parse(agent);
        let (os_code, os_name, os_version) = profile.os;
        assert_eq!(s(&ua.operating_system().code), Some(os_code), "{agent}");
        assert_eq!(s(&ua.operating_system().name), Some(os_name), "{agent}");
        assert_eq!(s(&ua.operating_system().version), Some(os_version), "{agent}");
        let (kind, code, name, version, engine, engine_version) = profile.client;
        assert_eq!(s(&ua.client().kind), Some(kind), "{agent}");
        assert_eq!(s(&ua.client().code), Some(code), "{agent}");
        assert_eq!(s(&ua.client().name), Some(name), "{agent}");
        assert_eq!(s(&ua.client().version), Some(version), "{agent}");
        assert_eq!(s(&ua.client().engine), Some(engine), "{agent}");
        assert_eq!(s(&ua.client().engine_version), Some(engine_version), "{agent}");
        let (device_kind, brand, model) = profile.device;
        assert_eq!(s(&ua.device().kind), Some(device_kind), "{agent}");
        assert_eq!(s(&ua.device().brand), brand, "{agent}");
        assert_eq!(s(&ua.device().model), model, "{agent}");
    }
}

/// `BotDetectorTest.php` and `MatomoCompatibilityTest::botProfiles()`.
#[test]
fn bots() {
    let bots: &[(&str, &str, &str)] = &[
        ("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", "Googlebot", "search crawler"),
        ("Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)", "Bingbot", "search crawler"),
    ];
    for (agent, name, category) in bots {
        let ua = UserAgent::parse(agent);
        let bot = ua.bot().expect("a bot");
        assert_eq!(&*bot.name, name.as_bytes(), "{agent}");
        assert_eq!(&*bot.category, category.as_bytes(), "{agent}");
    }
    let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/126.0.0.0 Safari/537.36";
    assert!(!UserAgent::parse(chrome).is_bot());
}
