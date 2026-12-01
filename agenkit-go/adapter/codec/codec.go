// Package codec provides message serialization and deserialization for the protocol adapter.
package codec

import (
	"encoding/json"
	"fmt"
	"time"

	"github.com/google/uuid"
	"github.com/scttfrdmn/agenkit/agenkit-go/agenkit"
)

const ProtocolVersion = "1.0"

// Envelope types
const (
	TypeRequest     = "request"
	TypeResponse    = "response"
	TypeError       = "error"
	TypeHeartbeat   = "heartbeat"
	TypeRegister    = "register"
	TypeUnregister  = "unregister"
	TypeStreamChunk = "stream_chunk"
	TypeStreamEnd   = "stream_end"
)

// Envelope represents a protocol message envelope.
type Envelope struct {
	Version   string                 `json:"version"`
	Type      string                 `json:"type"`
	ID        string                 `json:"id"`
	Timestamp string                 `json:"timestamp"`
	Payload   map[string]interface{} `json:"payload"`
}

// MessageData represents the serialized form of a Message.
type MessageData struct {
	Role      string                 `json:"role"`
	Content   string                 `json:"content"`
	Metadata  map[string]interface{} `json:"metadata"`
	Timestamp string                 `json:"timestamp"`
}

// ToolResultData represents the serialized form of a ToolResult.
type ToolResultData struct {
	Success  bool                   `json:"success"`
	Data     interface{}            `json:"data,omitempty"`
	Error    string                 `json:"error,omitempty"`
	Metadata map[string]interface{} `json:"metadata"`
}

// EncodeMessage converts a Message to its serializable form.
func EncodeMessage(msg *agenkit.Message) MessageData {
	return MessageData{
		Role:      msg.Role,
		Content:   msg.ContentString(),
		Metadata:  msg.Metadata,
		Timestamp: msg.Timestamp.Format(time.RFC3339Nano),
	}
}

// MessageDataFromMap converts a JSON-decoded message object, such as an
// envelope's payload["message"], to MessageData, checking each field's type
// instead of asserting it.
//
// Fields:
//   - role, content: required strings. Go's wire form carries content as a
//     string (see EncodeMessage), so structured content (an array or object)
//     is rejected rather than silently flattened.
//   - metadata: optional. A JSON object (map[string]interface{}) or the
//     map[string]string the gRPC transport produces. Absent or null becomes an
//     empty map.
//   - timestamp: optional string. Absent or null becomes "", which
//     DecodeMessage replaces with the current time.
//
// Any other type for a field is an error, so a missing or malformed field in
// client- or server-supplied JSON is reported instead of panicking.
func MessageDataFromMap(m map[string]interface{}) (MessageData, error) {
	role, err := requiredString(m, "role")
	if err != nil {
		return MessageData{}, err
	}
	content, err := requiredString(m, "content")
	if err != nil {
		return MessageData{}, err
	}

	data := MessageData{Role: role, Content: content}

	switch metadata := m["metadata"].(type) {
	case nil:
		data.Metadata = make(map[string]interface{})
	case map[string]interface{}:
		if metadata == nil {
			metadata = make(map[string]interface{})
		}
		data.Metadata = metadata
	case map[string]string:
		data.Metadata = make(map[string]interface{}, len(metadata))
		for k, v := range metadata {
			data.Metadata[k] = v
		}
	default:
		return MessageData{}, fmt.Errorf("field %q must be an object, got %s", "metadata", jsonTypeName(metadata))
	}

	switch timestamp := m["timestamp"].(type) {
	case nil:
	case string:
		data.Timestamp = timestamp
	default:
		return MessageData{}, fmt.Errorf("field %q must be a string, got %s", "timestamp", jsonTypeName(timestamp))
	}

	return data, nil
}

// requiredString returns m[key] if it is a string, or an error naming the
// field if it is absent, null, or another type.
func requiredString(m map[string]interface{}, key string) (string, error) {
	v, ok := m[key]
	if !ok || v == nil {
		return "", fmt.Errorf("missing required field %q", key)
	}
	s, ok := v.(string)
	if !ok {
		return "", fmt.Errorf("field %q must be a string, got %s", key, jsonTypeName(v))
	}
	return s, nil
}

// jsonTypeName names v's JSON type for error messages, falling back to the Go
// type for values that did not come from encoding/json.
func jsonTypeName(v interface{}) string {
	switch v.(type) {
	case nil:
		return "null"
	case bool:
		return "boolean"
	case float64, json.Number:
		return "number"
	case string:
		return "string"
	case []interface{}:
		return "array"
	case map[string]interface{}:
		return "object"
	default:
		return fmt.Sprintf("%T", v)
	}
}

// DecodeMessage converts serialized message data to a Message.
func DecodeMessage(data MessageData) (*agenkit.Message, error) {
	timestamp, err := time.Parse(time.RFC3339Nano, data.Timestamp)
	if err != nil {
		timestamp = time.Now().UTC()
	}

	return &agenkit.Message{
		Role:      data.Role,
		Content:   data.Content,
		Metadata:  data.Metadata,
		Timestamp: timestamp,
	}, nil
}

// EncodeToolResult converts a ToolResult to its serializable form.
func EncodeToolResult(result *agenkit.ToolResult) ToolResultData {
	return ToolResultData{
		Success:  result.Success,
		Data:     result.Data,
		Error:    result.Error,
		Metadata: result.Metadata,
	}
}

// DecodeToolResult converts serialized tool result data to a ToolResult.
func DecodeToolResult(data ToolResultData) *agenkit.ToolResult {
	return &agenkit.ToolResult{
		Success:  data.Success,
		Data:     data.Data,
		Error:    data.Error,
		Metadata: data.Metadata,
	}
}

// CreateRequestEnvelope creates a protocol request envelope.
func CreateRequestEnvelope(method string, agentName string, payload map[string]interface{}) *Envelope {
	if payload == nil {
		payload = make(map[string]interface{})
	}

	payload["method"] = method
	if agentName != "" {
		payload["agent_name"] = agentName
	}

	return &Envelope{
		Version:   ProtocolVersion,
		Type:      TypeRequest,
		ID:        uuid.New().String(),
		Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
		Payload:   payload,
	}
}

// CreateResponseEnvelope creates a protocol response envelope.
func CreateResponseEnvelope(requestID string, payload map[string]interface{}) *Envelope {
	if payload == nil {
		payload = make(map[string]interface{})
	}

	return &Envelope{
		Version:   ProtocolVersion,
		Type:      TypeResponse,
		ID:        requestID,
		Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
		Payload:   payload,
	}
}

// CreateErrorEnvelope creates a protocol error envelope.
func CreateErrorEnvelope(requestID, errorCode, errorMessage string, errorDetails map[string]interface{}) *Envelope {
	if errorDetails == nil {
		errorDetails = make(map[string]interface{})
	}

	payload := map[string]interface{}{
		"error_code":    errorCode,
		"error_message": errorMessage,
		"error_details": errorDetails,
	}

	return &Envelope{
		Version:   ProtocolVersion,
		Type:      TypeError,
		ID:        requestID,
		Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
		Payload:   payload,
	}
}

// CreateStreamChunkEnvelope creates a protocol stream chunk envelope.
func CreateStreamChunkEnvelope(requestID string, message MessageData) *Envelope {
	payload := map[string]interface{}{
		"message": message,
	}

	return &Envelope{
		Version:   ProtocolVersion,
		Type:      TypeStreamChunk,
		ID:        requestID,
		Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
		Payload:   payload,
	}
}

// CreateStreamEndEnvelope creates a protocol stream end envelope.
func CreateStreamEndEnvelope(requestID string) *Envelope {
	return &Envelope{
		Version:   ProtocolVersion,
		Type:      TypeStreamEnd,
		ID:        requestID,
		Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
		Payload:   make(map[string]interface{}),
	}
}

// ValidateEnvelope validates a protocol envelope.
func ValidateEnvelope(env *Envelope) error {
	if env.Version == "" {
		return fmt.Errorf("missing 'version' field in envelope")
	}

	if env.Version != ProtocolVersion {
		return fmt.Errorf("unsupported protocol version: %s", env.Version)
	}

	if env.Type == "" {
		return fmt.Errorf("missing 'type' field in envelope")
	}

	validTypes := map[string]bool{
		TypeRequest:     true,
		TypeResponse:    true,
		TypeError:       true,
		TypeHeartbeat:   true,
		TypeRegister:    true,
		TypeUnregister:  true,
		TypeStreamChunk: true,
		TypeStreamEnd:   true,
	}

	if !validTypes[env.Type] {
		return fmt.Errorf("invalid message type: %s", env.Type)
	}

	if env.ID == "" {
		return fmt.Errorf("missing 'id' field in envelope")
	}

	if env.Payload == nil {
		return fmt.Errorf("missing 'payload' field in envelope")
	}

	return nil
}

// EncodeBytes encodes an envelope to bytes for transmission.
func EncodeBytes(env *Envelope) ([]byte, error) {
	return json.Marshal(env)
}

// DecodeBytes decodes bytes to an envelope.
func DecodeBytes(data []byte) (*Envelope, error) {
	var env Envelope
	if err := json.Unmarshal(data, &env); err != nil {
		return nil, fmt.Errorf("failed to decode JSON: %w", err)
	}

	if err := ValidateEnvelope(&env); err != nil {
		return nil, err
	}

	return &env, nil
}
