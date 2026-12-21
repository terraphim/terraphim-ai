//! Integration tests for the server
//!
//! These tests are meant to be run against a running server.
//! We test the server by sending requests to it and checking the responses.
mod common;
#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use ahash::AHashMap;
    use terraphim_automata::AutomataPath;
    use terraphim_server::{
        CreateDocumentResponse, SearchResponse, ServerSecurity, Status, axum_server_with_security,
    };

    /// Config-plane bearer key the test server is started with (#3543).
    const CONFIG_API_KEY: &str = "integration-test-config-key";

    use std::{net::SocketAddr, time::Duration};
    use terraphim_config::{
        Config, ConfigBuilder, ConfigState, Haystack, KnowledgeGraph, KnowledgeGraphLocal, Role,
        ServiceType,
    };
    use terraphim_types::{KnowledgeGraphInputType, RelevanceFunction, RoleName};

    use terraphim_server::ConfigResponse;

    use serial_test::serial;

    // Sample config for testing
    fn sample_config() -> Config {
        let automata_path = AutomataPath::from_local("fixtures/term_to_id.json");
        let haystack = "fixtures/haystack".to_string();
        let system_operator_pages = tempfile::Builder::new()
            .prefix("system_operator_pages")
            .tempdir()
            .expect("failed to create tempdir")
            .keep();

        ConfigBuilder::new()
            .global_shortcut("Ctrl+X")
            .add_role(
                "Default",
                Role {
                    shortname: Some("Default".to_string()),
                    name: "Default".into(),
                    relevance_function: RelevanceFunction::TitleScorer,
                    theme: "spacelab".to_string(),
                    kg: None,
                    haystacks: vec![Haystack {
                        location: haystack.clone(),
                        service: ServiceType::Ripgrep,
                        read_only: false,
                        atomic_server_secret: None,
                        extra_parameters: std::collections::HashMap::new(),
                        fetch_content: false,
                    }],
                    terraphim_it: false,
                    ..Default::default()
                },
            )
            .add_role(
                "Engineer",
                Role {
                    shortname: Some("Engineer".into()),
                    name: "Engineer".into(),
                    relevance_function: RelevanceFunction::TitleScorer,
                    theme: "lumen".to_string(),
                    kg: Some(KnowledgeGraph {
                        automata_path: Some(automata_path.clone()),
                        knowledge_graph_local: Some(KnowledgeGraphLocal {
                            input_type: KnowledgeGraphInputType::Markdown,
                            path: system_operator_pages.clone(),
                        }),
                        public: true,
                        publish: true,
                    }),
                    haystacks: vec![Haystack {
                        location: haystack.clone(),
                        service: ServiceType::Ripgrep,
                        read_only: false,
                        fetch_content: false,
                        atomic_server_secret: None,
                        extra_parameters: std::collections::HashMap::new(),
                    }],
                    terraphim_it: false,
                    ..Default::default()
                },
            )
            .add_role(
                "System Operator",
                Role {
                    shortname: Some("operator".to_string()),
                    name: "System Operator".into(),
                    relevance_function: RelevanceFunction::TerraphimGraph,
                    theme: "superhero".to_string(),
                    kg: Some(KnowledgeGraph {
                        automata_path: Some(automata_path),
                        knowledge_graph_local: Some(KnowledgeGraphLocal {
                            input_type: KnowledgeGraphInputType::Markdown,
                            path: system_operator_pages,
                        }),
                        public: true,
                        publish: true,
                    }),
                    haystacks: vec![Haystack {
                        location: haystack.clone(),
                        service: ServiceType::Ripgrep,
                        read_only: false,
                        atomic_server_secret: None,
                        extra_parameters: std::collections::HashMap::new(),
                        fetch_content: false,
                    }],
                    terraphim_it: false,
                    ..Default::default()
                },
            )
            .build()
            .unwrap()
    }

    async fn start_server() -> SocketAddr {
        // Always use a random port to avoid conflicts between tests
        let port = portpicker::pick_unused_port().expect("Failed to find unused port");
        let server_hostname = SocketAddr::from(([127, 0, 0, 1], port));

        let mut config = sample_config();
        let config_state = ConfigState::new(&mut config)
            .await
            .expect("Failed to create config state");

        tokio::spawn(async move {
            axum_server_with_security(
                server_hostname,
                config_state,
                ServerSecurity::with_api_key(CONFIG_API_KEY),
            )
            .await
            .expect("Server failed to start");
        });

        server_hostname
    }

    async fn wait_for_server_ready(address: SocketAddr) {
        let client = terraphim_service::http_client::create_default_client()
            .expect("Failed to create HTTP client");
        let health_url = format!("http://{}/health", address);

        let mut attempts = 0;
        loop {
            match client.get(&health_url).send().await {
                Ok(response) if response.status() == 200 => {
                    println!("Server is ready at {}", address);
                    break;
                }
                _ => {
                    if attempts >= 5 {
                        panic!("Server did not become ready in time at {}", address);
                    }
                    println!("Waiting for server to become ready...");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    attempts += 1;
                }
            }
        }
    }

    /// Initialize the server once and use it for all tests
    async fn ensure_server_started() -> SocketAddr {
        let server_addr = start_server().await;
        wait_for_server_ready(server_addr).await;
        server_addr
    }

    // test search document with POST method
    #[tokio::test]
    #[serial]
    async fn test_post_search_document() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;
        let client = terraphim_service::http_client::create_default_client()
            .expect("Failed to create HTTP client");
        let response = client
            .post(format!("http://{server}/documents/search"))
            .header("Content-Type", "application/json")
            .body(
                r#"
            {
                "search_term": "trained operators and maintainers",
                "skip": 0,
                "limit": 10,
                "role": "System Operator"
            }
            "#,
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    #[serial]
    async fn test_search_documents() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;
        let response = reqwest::get(format!("http://{server}/documents/search?search_term=trained%20operators%20and%20maintainers&skip=0&limit=10&role=System%20Operator")).await.unwrap();
        assert_eq!(response.status(), 200);
    }

    #[tokio::test]
    #[serial]
    async fn test_search_documents_without_role() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;

        let url = format!("http://{server}/documents/search?search_term=system&skip=0&limit=10");
        let response = reqwest::get(url).await.unwrap();
        assert_eq!(response.status(), 200);

        // The response body should be of this form:
        // {
        //     "status": "success",
        //     "total": 6,
        //     "results": [
        //       {
        //           "id": "981a5fdaa157cec9",
        //           "stub": null,
        //           "title": "fixtures/haystack/Transition.md",
        //           "url": "fixtures/haystack/Transition.md",
        //           "body": "Trained operators and maintainers",
        //           "tags": [
        //               "trained operators and maintainers"
        //           ],
        //           "rank": 10
        //       },
        //       ...
        //     ]
        // }
        let response: SearchResponse = response.json().await.unwrap();
        println!("{:#?}", response);
        assert!(matches!(response.status, Status::Success));
        assert!(response.total > 0);
        assert_eq!(response.total, response.results.len());
        let documents = response.results;

        // Check that all documents contain the search term and are located in the haystack
        for document in documents {
            println!("{:#?}", document);
            assert!(document.body.to_lowercase().contains("system"));
            //TODO: tags are not populated for default role, only for KG based roles
            // assert_eq!(
            //     document.tags,
            //     Some(vec!["trained operators and maintainers".to_string()])
            // );
            assert!(document.url.contains("fixtures/haystack/"));
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_search_documents_without_limit() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;

        let response = reqwest::get(format!(
            "http://{server}/documents/search?search_term=system&skip=0",
        ))
        .await
        .unwrap();
        assert_eq!(response.status(), 200);

        let response: SearchResponse = response.json().await.unwrap();
        println!("{:#?}", response);
        assert!(matches!(response.status, Status::Success));
        assert!(response.total > 0);
        assert_eq!(response.total, response.results.len());
        let documents = response.results;

        // Check that all documents contain the search term and are located in the haystack
        for document in documents {
            println!("{:#?}", document);
            assert!(document.body.to_lowercase().contains("system"));
            assert!(document.url.contains("fixtures/haystack/"));
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_get_config() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;
        let response = reqwest::Client::new()
            .get(format!("http://{server}/config"))
            .bearer_auth(CONFIG_API_KEY)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);

        // Check that the config is valid JSON and contains the expected roles
        let response: ConfigResponse = response.json().await.unwrap();
        assert!(matches!(response.status, Status::Success));
        assert!(
            response
                .config
                .roles
                .contains_key(&RoleName::new("System Operator"))
        );
        assert!(
            response
                .config
                .roles
                .contains_key(&RoleName::new("Engineer"))
        );
    }

    /// test update config
    #[tokio::test]
    #[serial]
    async fn test_update_config() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;
        let config_url = format!("http://{server}/config");

        let response = reqwest::Client::new()
            .get(&config_url)
            .bearer_auth(CONFIG_API_KEY)
            .send()
            .await
            .unwrap();
        let etag = response.headers()["etag"].to_str().unwrap().to_string();
        let orig_config: ConfigResponse = response.json().await.unwrap();
        assert!(matches!(orig_config.status, Status::Success));
        assert_eq!(orig_config.config.default_role, "Default".into());
        assert_eq!(
            orig_config.config.global_shortcut,
            Some("Ctrl+X".to_string())
        );

        let mut new_config = orig_config.config.clone();
        new_config.default_role = "Engineer".to_string().into();
        new_config.global_shortcut = Some("Ctrl+P".to_string());
        let client = terraphim_service::http_client::create_default_client()
            .expect("Failed to create HTTP client");
        let response = client
            .post(&config_url)
            .bearer_auth(CONFIG_API_KEY)
            .header("If-Match", etag)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(serde_json::to_string(&new_config).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);

        let new_config: ConfigResponse = response.json().await.unwrap();
        assert!(matches!(orig_config.status, Status::Success));
        assert_eq!(new_config.config.default_role, "Engineer".into());
        assert_eq!(
            new_config.config.global_shortcut,
            Some("Ctrl+P".to_string())
        );
    }

    #[tokio::test]
    #[serial]
    async fn test_create_document() {
        crate::common::use_hermetic_settings();
        let server = ensure_server_started().await;
        let client = terraphim_service::http_client::create_default_client()
            .expect("Failed to create HTTP client");
        let response = client.post(format!("http://{server}/documents"))
            .header("Content-Type", "application/json")
            // TODO: Do we want to set the ID here or want the server to
            // generate it?
            .body(r#"
            {
                "id": "Title of the document",
                "title": "Title of the document",
                "url": "url_of_the_document",
                "body": "I am a text with the word Life cycle concepts and bar and Trained operators and maintainers, some bingo words Paradigm Map and project planning, then again: some bingo words Paradigm Map and project planning, then repeats: Trained operators and maintainers, project direction"
            }
            "#)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let response: CreateDocumentResponse = response.json().await.unwrap();
        assert!(matches!(response.status, Status::Success));
        assert_eq!(response.id, "Title of the document");
    }
}
