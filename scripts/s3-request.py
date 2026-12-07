#!/usr/bin/env python3
"""Small SigV4 helper for the local Garage backup/restore drill."""

import datetime
import hashlib
import hmac
import os
import sys
import urllib.error
import urllib.parse
import urllib.request


def signed_request(method: str, endpoint: str, bucket: str, key: str, payload: bytes) -> bytes:
    parsed = urllib.parse.urlsplit(endpoint)
    path = "/" + urllib.parse.quote(bucket, safe="-_.~") + "/" + urllib.parse.quote(key, safe="/-_.~")
    host = parsed.netloc
    payload_hash = hashlib.sha256(payload).hexdigest()
    now = datetime.datetime.now(datetime.timezone.utc)
    timestamp = now.strftime("%Y%m%dT%H%M%SZ")
    day = now.strftime("%Y%m%d")
    canonical_headers = (
        f"host:{host}\n"
        f"x-amz-content-sha256:{payload_hash}\n"
        f"x-amz-date:{timestamp}\n"
    )
    signed_headers = "host;x-amz-content-sha256;x-amz-date"
    canonical_request = "\n".join(
        [method, path, "", canonical_headers, signed_headers, payload_hash]
    )
    scope = f"{day}/garage/s3/aws4_request"
    to_sign = "\n".join(
        [
            "AWS4-HMAC-SHA256",
            timestamp,
            scope,
            hashlib.sha256(canonical_request.encode()).hexdigest(),
        ]
    )
    secret = os.environ["SPECSPACE_DRILL_SECRET"].encode()
    access = os.environ["SPECSPACE_DRILL_ACCESS"]
    date_key = hmac.new(b"AWS4" + secret, day.encode(), hashlib.sha256).digest()
    region_key = hmac.new(date_key, b"garage", hashlib.sha256).digest()
    service_key = hmac.new(region_key, b"s3", hashlib.sha256).digest()
    signing_key = hmac.new(service_key, b"aws4_request", hashlib.sha256).digest()
    signature = hmac.new(signing_key, to_sign.encode(), hashlib.sha256).hexdigest()
    authorization = (
        f"AWS4-HMAC-SHA256 Credential={access}/{scope}, "
        f"SignedHeaders={signed_headers}, Signature={signature}"
    )
    request = urllib.request.Request(
        urllib.parse.urlunsplit((parsed.scheme, host, path, "", "")),
        data=payload if method in ("PUT", "POST") else None,
        method=method,
        headers={
            "Authorization": authorization,
            "x-amz-content-sha256": payload_hash,
            "x-amz-date": timestamp,
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=15) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        sys.stderr.write(error.read().decode("utf-8", errors="replace"))
        raise


def main() -> None:
    if len(sys.argv) not in (5, 6, 7):
        raise SystemExit(
            "usage: s3-request.py METHOD ENDPOINT BUCKET KEY [INPUT_FILE [OUTPUT_FILE]]"
        )
    method, endpoint, bucket, key = sys.argv[1:5]
    input_file = sys.argv[5] if method == "PUT" and len(sys.argv) >= 6 else ""
    payload = open(input_file, "rb").read() if method == "PUT" and input_file else b""
    result = signed_request(method, endpoint, bucket, key, payload)
    if method == "GET":
        output_file = sys.argv[5] if len(sys.argv) >= 6 else ""
        if output_file:
            with open(output_file, "wb") as output:
                output.write(result)
        else:
            sys.stdout.buffer.write(result)


if __name__ == "__main__":
    main()
