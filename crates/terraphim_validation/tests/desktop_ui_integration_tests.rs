#![cfg(feature = "desktop-ui-tests")]
//! Desktop UI Testing Integration Tests
//!
//! Integration tests for the desktop UI testing framework.

use terraphim_validation::testing::desktop_ui::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_result_utils_aggregation() {
        let results = vec![
            UITestResult {
                name: "Test 1".to_string(),
                status: UITestStatus::Pass,
                message: Some("Passed".to_string()),
                details: None,
                duration_ms: Some(100),
            },
            UITestResult {
                name: "Test 2".to_string(),
                status: UITestStatus::Fail,
                message: Some("Failed".to_string()),
                details: None,
                duration_ms: Some(150),
            },
            UITestResult {
                name: "Test 3".to_string(),
                status: UITestStatus::Pass,
                message: Some("Passed".to_string()),
                details: None,
                duration_ms: Some(120),
            },
        ];

        let aggregated = ResultUtils::aggregate_ui_results(results);

        assert_eq!(aggregated.total, 3);
        assert_eq!(aggregated.passed, 2);
        assert_eq!(aggregated.failed, 1);
        assert_eq!(aggregated.skipped, 0);
        assert!((aggregated.success_rate - 66.666).abs() < 0.1);
    }

    #[tokio::test]
    async fn test_test_data_generation() {
        let queries = TestDataUtils::generate_test_search_queries();
        assert!(!queries.is_empty());
        assert!(queries.contains(&"machine learning".to_string()));

        let config = TestDataUtils::generate_test_config();
        assert!(config.contains_key("theme"));
        assert!(config.contains_key("language"));
        assert!(config.contains_key("auto_save"));
    }
}
