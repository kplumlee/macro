package main

import (
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

// A representative MinIO ObjectCreated webhook body (trimmed but shape-faithful).
const minioEvent = `{
  "EventName": "s3:ObjectCreated:Put",
  "Key": "doc-storage/user/42/report.pdf",
  "Records": [{
    "eventVersion": "2.0",
    "eventSource": "minio:s3",
    "awsRegion": "us-east-1",
    "eventTime": "2026-11-29T19:40:00.000Z",
    "eventName": "s3:ObjectCreated:Put",
    "userIdentity": {"principalId": "ANOTREAL"},
    "requestParameters": {"sourceIPAddress": "10.0.0.5"},
    "responseElements": {"x-amz-request-id": "abc", "x-amz-id-2": "def"},
    "s3": {
      "s3SchemaVersion": "1.0",
      "configurationId": "FINALIZER:webhook",
      "bucket": {"name": "doc-storage", "ownerIdentity": {"principalId": "minio"}, "arn": "arn:aws:s3:::doc-storage"},
      "object": {"key": "user%2F42%2Freport.pdf", "size": 1024, "eTag": "x", "sequencer": "1"}
    }
  }]
}`

// This mirrors the finalizer's own parser (services/document_upload_finalizer_handler
// /src/inbound/s3_notification.rs) so we prove the forwarded body is consumable.
type finalizerView struct {
	Records []struct {
		EventName string `json:"eventName"`
		S3        struct {
			Bucket struct {
				Name string `json:"name"`
			} `json:"bucket"`
			Object struct {
				Key string `json:"key"`
			} `json:"object"`
		} `json:"s3"`
	} `json:"Records"`
}

func TestNormalizeStripsPrefixAndKeepsFields(t *testing.T) {
	out, err := normalize([]byte(minioEvent))
	if err != nil {
		t.Fatalf("normalize: %v", err)
	}
	var fv finalizerView
	if err := json.Unmarshal(out, &fv); err != nil {
		t.Fatalf("finalizer cannot parse normalized body: %v", err)
	}
	if len(fv.Records) != 1 {
		t.Fatalf("want 1 record, got %d", len(fv.Records))
	}
	r := fv.Records[0]
	if r.EventName != "ObjectCreated:Put" {
		t.Errorf("eventName not stripped: %q", r.EventName)
	}
	if r.S3.Bucket.Name != "doc-storage" {
		t.Errorf("bucket lost: %q", r.S3.Bucket.Name)
	}
	if r.S3.Object.Key != "user%2F42%2Freport.pdf" {
		t.Errorf("key lost/changed: %q", r.S3.Object.Key)
	}
	// Top-level MinIO-only fields must be gone; only Records remains.
	var top map[string]json.RawMessage
	_ = json.Unmarshal(out, &top)
	if _, ok := top["EventName"]; ok {
		t.Error("top-level EventName should be dropped")
	}
	if _, ok := top["Key"]; ok {
		t.Error("top-level Key should be dropped")
	}
}

func TestNormalizeRejectsEmpty(t *testing.T) {
	if _, err := normalize([]byte(`{"Records":[]}`)); err == nil {
		t.Error("expected error on empty Records")
	}
	if _, err := normalize([]byte(`not json`)); err == nil {
		t.Error("expected error on bad json")
	}
}

func TestIsObjectCreated(t *testing.T) {
	out, _ := normalize([]byte(minioEvent))
	if !isObjectCreated(out) {
		t.Error("ObjectCreated event not detected")
	}
	// A test event (no ObjectCreated) should not be treated as a create.
	testEvent := `{"Records":[{"eventName":"s3:TestEvent","s3":{"bucket":{"name":"x"},"object":{"key":"y"}}}]}`
	norm, _ := normalize([]byte(testEvent))
	if isObjectCreated(norm) {
		t.Error("TestEvent should not be ObjectCreated")
	}
}

func TestSendSuccessAndFailure(t *testing.T) {
	var gotBody, gotAction, gotQueue string
	ok := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_ = r.ParseForm()
		gotAction = r.Form.Get("Action")
		gotQueue = r.Form.Get("QueueUrl")
		gotBody = r.Form.Get("MessageBody")
		io.WriteString(w, "<SendMessageResponse/>")
	}))
	defer ok.Close()
	s := &sqsSender{endpoint: ok.URL, queueURL: "http://localstack:4566/000000000000/document-upload-finalizer-queue", client: &http.Client{Timeout: 5 * time.Second}}
	if err := s.send([]byte(`{"Records":[]}`)); err != nil {
		t.Fatalf("send should succeed: %v", err)
	}
	if gotAction != "SendMessage" || !strings.HasSuffix(gotQueue, "document-upload-finalizer-queue") || gotBody != `{"Records":[]}` {
		t.Errorf("unexpected form: action=%q queue=%q body=%q", gotAction, gotQueue, gotBody)
	}

	bad := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(500)
	}))
	defer bad.Close()
	s.endpoint = bad.URL
	if err := s.send([]byte(`{}`)); err == nil {
		t.Error("send should fail on 500 so MinIO retries")
	}
}

func TestHandleEventDuplicateDeliveryOk(t *testing.T) {
	var count int
	ok := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		count++
		io.WriteString(w, "ok")
	}))
	defer ok.Close()
	s := &sqsSender{endpoint: ok.URL, queueURL: "q", client: &http.Client{Timeout: 5 * time.Second}}
	for i := 0; i < 2; i++ {
		rr := httptest.NewRecorder()
		req := httptest.NewRequest("POST", "/events/finalizer", strings.NewReader(minioEvent))
		handleEvent(rr, req, s)
		if rr.Code != 200 {
			t.Fatalf("delivery %d: want 200, got %d", i, rr.Code)
		}
	}
	if count != 2 {
		t.Errorf("want 2 sends, got %d", count)
	}
}
