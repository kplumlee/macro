# syntax=docker/dockerfile:1
# MinIO built from AGPLv3 source. MinIO gated their published images behind auth
# in 2025; we build our own so the deployment never depends on a registry that
# can lock us out ("fully functioning self-hosted version"). Pinned to a release
# tag; the Go toolchain and the source commit fully determine the binary.
ARG MINIO_REF=RELEASE.2025-07-23T15-54-02Z
FROM golang:1.24-alpine AS build
ARG MINIO_REF
RUN apk add --no-cache git ca-certificates
WORKDIR /src
RUN git clone --depth 1 --branch "${MINIO_REF}" https://github.com/minio/minio . \
 && CGO_ENABLED=0 go build -tags kqueue -trimpath \
      -ldflags "-s -w -X github.com/minio/minio/cmd.Version=${MINIO_REF}" \
      -o /out/minio . \
 && /out/minio --version

FROM alpine:3.21
RUN apk add --no-cache ca-certificates && addgroup -S minio && adduser -S -G minio minio
COPY --from=build /out/minio /usr/bin/minio
ENV MINIO_UPDATE=off
EXPOSE 9000 9001
USER minio:minio
ENTRYPOINT ["/usr/bin/minio"]
CMD ["server", "/data", "--console-address", ":9001"]
