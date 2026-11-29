# syntax=docker/dockerfile:1
FROM golang:1.23.4-alpine AS build
WORKDIR /src
COPY go.mod .
COPY main.go .
RUN CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /bridge .

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /bridge /bridge
EXPOSE 8080
ENV PORT=8080
USER nonroot:nonroot
ENTRYPOINT ["/bridge"]
