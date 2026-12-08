\set ON_ERROR_STOP on

-- Run as the schema owner after the document migrations have committed.
SET lock_timeout = '2s';
SET statement_timeout = '5min';

ALTER TABLE :"billium_schema".billium_document_finalization
    VALIDATE CONSTRAINT billium_document_finalization_document_type_check;
ALTER TABLE :"billium_schema".billium_document_series
    VALIDATE CONSTRAINT billium_document_series_document_type_check;
ALTER TABLE :"billium_schema".billium_document_legal
    VALIDATE CONSTRAINT billium_document_legal_document_type_check,
    VALIDATE CONSTRAINT billium_document_legal_invoice_fk,
    VALIDATE CONSTRAINT billium_document_legal_closing_type_check,
    VALIDATE CONSTRAINT billium_document_legal_invoice_link_check;
