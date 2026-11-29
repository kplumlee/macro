// s3-sqs-bridge converts MinIO bucket-notification webhooks into AWS S3
// event-notification messages on an SQS queue, so Macro's document-upload
// finalizer (which consumes classic S3 ObjectCreated events) works unchanged
// against self-hosted MinIO + ElasticMQ.
//
// MinIO already POSTs an AWS-shaped {"Records":[...]} body, but its eventName is
// "s3:ObjectCreated:Put". Macro's lenient finalizer parser tolerates that prefix,
// but static_file_service's strict enum does not, so we strip the "s3:" prefix
// and forward only {"Records":[...]}. We return 2xx only after the SQS send
// succeeds; MinIO retries non-2xx and (with its persistent queue_dir) survives a
// bridge or broker outage, giving at-least-once delivery.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"strings"
	"time"
)

// normalize turns a MinIO webhook body into the S3-event body SQS should carry:
// {"Records":[...]} with each record's eventName stripped of its "s3:" prefix.
// All other record fields are preserved. Returns an error if there are no records.
func normalize(minioBody []byte) ([]byte, error) {
	var env struct {
		Records []map[string]interface{} `json:"Records"`
	}
	if err := json.Unmarshal(minioBody, &env); err != nil {
		return nil, fmt.Errorf("decoding minio event: %w", err)
	}
	if len(env.Records) == 0 {
		return nil, fmt.Errorf("event has no Records")
	}
	for _, rec := range env.Records {
		if name, ok := rec["eventName"].(string); ok {
			rec["eventName"] = strings.TrimPrefix(name, "s3:")
		}
	}
	out := map[string]interface{}{"Records": env.Records}
	return json.Marshal(out)
}

// isObjectCreated reports whether the body carries at least one ObjectCreated
// record (after normalization). Non-create events (e.g. test events) are acked
// without an SQS send.
func isObjectCreated(sqsBody []byte) bool {
	var env struct {
		Records []struct {
			EventName string `json:"eventName"`
		} `json:"Records"`
	}
	if err := json.Unmarshal(sqsBody, &env); err != nil {
		return false
	}
	for _, r := range env.Records {
		if strings.HasPrefix(r.EventName, "ObjectCreated:") {
			return true
		}
	}
	return false
}

type sqsSender struct {
	endpoint string // SQS-compatible endpoint (the aws-gateway, or ElasticMQ directly)
	queueURL string
	client   *http.Client
}

// send delivers body to the queue via the SQS query protocol (ElasticMQ accepts
// it and ignores auth). Returns an error on any non-2xx or transport failure.
func (s *sqsSender) send(body []byte) error {
	form := url.Values{}
	form.Set("Action", "SendMessage")
	form.Set("QueueUrl", s.queueURL)
	form.Set("MessageBody", string(body))
	form.Set("Version", "2012-11-05")
	resp, err := s.client.Post(s.endpoint, "application/x-www-form-urlencoded",
		strings.NewReader(form.Encode()))
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	rb, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
	if resp.StatusCode/100 != 2 {
		return fmt.Errorf("sqs send failed: %d %s", resp.StatusCode, bytes.TrimSpace(rb))
	}
	return nil
}

func main() {
	port := getenv("PORT", "8080")
	sender := &sqsSender{
		endpoint: getenv("SQS_ENDPOINT", "http://localstack:4566"),
		queueURL: os.Getenv("FINALIZER_QUEUE_URL"),
		client:   &http.Client{Timeout: 15 * time.Second},
	}
	if sender.queueURL == "" {
		log.Fatal("FINALIZER_QUEUE_URL is required")
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/health", func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
		_, _ = io.WriteString(w, "ok\n")
	})
	mux.HandleFunc("/events/finalizer", func(w http.ResponseWriter, r *http.Request) {
		handleEvent(w, r, sender)
	})

	log.Printf("s3-sqs-bridge listening on :%s -> %s (%s)", port, sender.endpoint, sender.queueURL)
	srv := &http.Server{Addr: ":" + port, Handler: mux, ReadHeaderTimeout: 10 * time.Second}
	log.Fatal(srv.ListenAndServe())
}

func handleEvent(w http.ResponseWriter, r *http.Request, sender *sqsSender) {
	raw, err := io.ReadAll(io.LimitReader(r.Body, 8<<20))
	if err != nil {
		http.Error(w, "read error", http.StatusBadRequest)
		return
	}
	sqsBody, err := normalize(raw)
	if err != nil {
		// Unparseable or empty: ack so MinIO does not hot-loop retrying a bad event.
		log.Printf("skipping event: %v", err)
		w.WriteHeader(http.StatusOK)
		return
	}
	if !isObjectCreated(sqsBody) {
		w.WriteHeader(http.StatusOK) // e.g. MinIO test event
		return
	}
	if err := sender.send(sqsBody); err != nil {
		// Non-2xx => MinIO retries (and buffers in its persistent queue_dir).
		log.Printf("sqs send error (will be retried by MinIO): %v", err)
		http.Error(w, "sqs send failed", http.StatusBadGateway)
		return
	}
	w.WriteHeader(http.StatusOK)
}

func getenv(k, def string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return def
}
