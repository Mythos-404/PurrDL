use crate::protocol::JsonRpcError;
use serde_json::Value;

/// Validates Aria2's `token:<secret>` first-parameter convention and returns the remaining parameters.
pub fn verify_and_strip_token<'a>(
    expected_secret: &str,
    params: &'a [Value],
) -> Result<&'a [Value], JsonRpcError> {
    if let Some(Value::String(first)) = params.first()
        && let Some(provided) = first.strip_prefix("token:")
    {
        if !expected_secret.is_empty() && provided != expected_secret {
            return Err(JsonRpcError::unauthorized());
        }
        return Ok(&params[1..]);
    }

    if !expected_secret.is_empty() {
        return Err(JsonRpcError::unauthorized());
    }
    Ok(params)
}
