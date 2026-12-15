FROM python:3.13-alpine3.22@sha256:e81548ac35b07a3bd4805f275107592ef458b1e893c0e04d45aedaa19416cca5
RUN mkdir -p /data
COPY counter.py /counter.py
ENTRYPOINT ["python3", "-u", "/counter.py"]
CMD ["web"]
