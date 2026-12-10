use super::*;

#[test]
fn model_list_json_preserves_credential_identity() {
    let report = ModelListRouteReport {
        provider: "provider".into(),
        model: "model".into(),
        method: "api key".into(),
        api_method: "catalog-credential".into(),
        available: true,
    };
    let json = serde_json::to_value(report).unwrap();
    assert_eq!(json["api_method"], "catalog-credential");
    assert_eq!(json["method"], "api key");
}
