FROM python:3.13-alpine3.21
RUN apk add --no-cache iproute2
COPY --chmod=0644 probe.py /opt/rf-network-qualification/probe.py
RUN chmod 0755 /opt/rf-network-qualification && \
    python3 -c "import os; os.setgid(65532); os.setuid(65532); open('/opt/rf-network-qualification/probe.py', 'rb').read()"
ENTRYPOINT ["python3", "/opt/rf-network-qualification/probe.py"]
